//! The onboarding chrome and each step's section.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, ClickEvent, Context, Div, ElementId, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Transformation, Window, anchored, deferred, div,
    percentage, prelude::FluentBuilder, px, relative,
};

use super::OnboardingView;
use crate::i18n;
use crate::ui::a11y::Accessible;
use crate::{
    product::{
        controls::icon,
        onboarding::{
            Access, Permission, PermissionAction, Section, Step, TrialPhase, permission_action,
            section,
        },
    },
    ui::theme::{Theme, radius, system_font, theme},
};

fn text(size: f32, line: f32) -> Div {
    div().text_size(px(size)).line_height(px(line))
}

fn spinner(id: impl Into<ElementId>, size: f32, color: Hsla) -> impl IntoElement {
    icon("product/LoaderCircleIcon.svg", size, color).with_animation(
        id,
        Animation::new(Duration::from_secs(1)).repeat(),
        |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
    )
}

/// The compact button: 40px tall, a medium 14px label.
fn button(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .h(px(40.))
        .px_5()
        .rounded(radius::CONTROL)
        .text_size(px(14.))
        .line_height(px(20.))
        .font_weight(crate::ui::theme::MEDIUM)
        .cursor_pointer()
}

fn primary_button(id: impl Into<ElementId>, colors: &Theme) -> Stateful<Div> {
    let hover = colors.primary_hover;
    button(id)
        .bg(colors.primary)
        .text_color(colors.primary_foreground)
        .hover(move |style| style.bg(hover))
}

/// One step's row: its status mark and label.
fn step_row(
    _id: &'static str,
    status: StepStatus,
    label: impl Into<SharedString>,
    colors: &Theme,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(match status {
            StepStatus::Done => {
                icon("product/CheckmarkCircle02Icon.svg", 16., colors.success).into_any_element()
            }
            StepStatus::Failed => {
                icon("product/CancelCircleIcon.svg", 16., colors.destructive).into_any_element()
            }
        })
        .child(
            text(14., 20.)
                .text_color(if status == StepStatus::Failed {
                    colors.destructive
                } else {
                    colors.muted_foreground
                })
                .child(label.into()),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Done,
    Failed,
}

/// What the open step says above its controls.
struct Heading {
    title: &'static str,
    why: &'static str,
    /// Fine print shown only when the (i) beside the reason is pressed.
    detail: Option<&'static str>,
    skippable: bool,
}

/// Under "Continue with Google": Google sign-in also asks for the calendar, so Google's
/// prominent-disclosure rule wants what is read, why, and the AI provider's part said here.
const GOOGLE_SIGN_IN_DISCLOSURE: &str = "Continue with Google also gives Takeaway read-only access to your Google Calendar. It reads event titles, times, attendees and meeting links to show your meetings and name your notes. Your AI provider sees them only to write your notes, never to train AI.";

const TERMS_URL: &str = "https://theconveniencestore.ai/terms";
const PRIVACY_URL: &str = "https://theconveniencestore.ai/privacy";
/// The privacy page's "Google user data" section.
const GOOGLE_DATA_URL: &str = "https://theconveniencestore.ai/privacy#google-user-data";

/// A line of muted text whose `<n>...</n>` spans are links to `urls[n]`, opened in the browser.
fn linked_line(
    id: &'static str,
    msgid: &'static str,
    urls: &[&'static str],
    colors: &Theme,
    cx: &App,
) -> Div {
    let foreground = colors.foreground;
    let locale = i18n::current_locale(cx);
    text(13., 18.)
        .max_w(px(520.))
        .flex()
        .flex_wrap()
        .text_color(colors.muted_foreground)
        .children(i18n::rich_segments(i18n::t(msgid, cx)).into_iter().map(
            |segment| match segment {
                i18n::RichSegment::Text(text) => div().child(text).into_any_element(),
                i18n::RichSegment::Tagged { index, text } => {
                    let url = urls[index];
                    div()
                        .id((id, index))
                        .a11y_link(text.clone())
                        .a11y_language(locale)
                        .underline()
                        .cursor_pointer()
                        .hover(move |style| style.text_color(foreground))
                        .on_click(move |_: &ClickEvent, _, cx| cx.open_url(url))
                        .child(text)
                        .into_any_element()
                }
            },
        ))
}

/// Under "Connect Google Calendar", in the words Google's review expects.
const GOOGLE_CALENDAR_DISCLOSURE: &str = "Takeaway can read your Google calendars and their events, such as titles, times, attendees and meeting links. Takeaway uses them to show upcoming meetings, remind you before they start and name your notes. Its AI provider sees them only to write your notes and answer your questions, never to train AI. Takeaway never changes your calendar.";

/// The trial dialog's screen for a phase the trial's tier decides.
fn tier_screen(trial: Option<&TrialPhase>) -> Option<(&'static str, &'static str)> {
    use crate::product::trial::{Dialog, tier_screen};
    let dialog = match trial? {
        TrialPhase::Small => Dialog::Small,
        TrialPhase::NoTrial(why) => Dialog::NoTrial(*why),
        _ => return None,
    };
    tier_screen(&dialog).map(|(title, line, _)| (title, line))
}

/// What the signed-in account step says about the plan it found.
fn signed_in_why(trial: Option<&TrialPhase>) -> &'static str {
    if let Some((_, line)) = tier_screen(trial) {
        return line;
    }
    match trial {
        Some(TrialPhase::Started { .. }) => {
            "Your free trial is on. Transcripts and notes are included."
        }
        Some(TrialPhase::AlreadyPaid) => "Your plan is active. Transcripts and notes are included.",
        Some(TrialPhase::Checkout) => {
            "Your free trial was used. Choose a plan to keep getting transcripts and notes."
        }
        Some(TrialPhase::NotEligible | TrialPhase::Small | TrialPhase::NoTrial(_)) | None => {
            "Your account is ready."
        }
    }
}

/// The short name each step has in the step list.
fn step_label(step: Step) -> &'static str {
    match step {
        Step::Permissions => "Permissions",
        Step::Login => "Account",
        Step::Calendar => "Calendar",
        Step::Final => "Start",
    }
}

impl OnboardingView {
    /// The open step's heading, its reason in plain words, its controls and, when it can
    /// wait, a way past it.
    fn open_step(
        &self,
        heading: Heading,
        content: AnyElement,
        colors: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Heading {
            title,
            why,
            detail,
            skippable,
        } = heading;
        let position = self
            .steps
            .iter()
            .position(|step| *step == self.current)
            .unwrap_or_default();
        let title = i18n::t_resolved(title, cx);
        let skip = i18n::t_resolved("Skip for now", cx);
        let step = SharedString::from(format!("onboarding-step-{:?}", self.current));
        let column = div()
            .w_full()
            .flex()
            .flex_col()
            .when(self.steps.len() > 1, |column| {
                column.child(
                    text(13., 18.)
                        .font_weight(crate::ui::theme::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(i18n::tf(
                            "Step {step} of {total}",
                            &[
                                ("step", &(position + 1).to_string()),
                                ("total", &self.steps.len().to_string()),
                            ],
                            cx,
                        )),
                )
            })
            .child(
                text(30., 34.)
                    .id("onboarding-step-title")
                    .a11y_heading(title.text, 2)
                    .a11y_language(title.locale)
                    .mt_2()
                    .font_family(crate::ui::theme::serif_font(cx))
                    .font_weight(crate::ui::theme::SERIF_WEIGHT)
                    .child(title.text),
            )
            .child(
                div()
                    .max_w(px(520.))
                    .mt_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        text(15., 22.)
                            .text_color(colors.muted_foreground)
                            .child(why),
                    )
                    .when_some(detail, |row, _| {
                        let label = i18n::t_resolved("More about this", cx);
                        row.child(
                            div()
                                .id("onboarding-detail-toggle")
                                .a11y_button(label.text)
                                .a11y_language(label.locale)
                                .flex_none()
                                .cursor_pointer()
                                .opacity(if self.show_detail { 1. } else { 0.7 })
                                .hover(|style| style.opacity(1.))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.show_detail = !this.show_detail;
                                    cx.notify();
                                }))
                                .child(icon("InfoIcon.svg", 14., colors.muted_foreground)),
                        )
                    }),
            )
            .when_some(detail.filter(|_| self.show_detail), |column, detail| {
                column.child(
                    text(13., 19.)
                        .max_w(px(520.))
                        .mt_2()
                        .text_color(colors.muted_foreground)
                        .child(i18n::t(detail, cx)),
                )
            })
            .child(div().mt_6().child(content))
            .when(skippable, |column| {
                column.child(
                    div()
                        .id(SharedString::from(format!(
                            "onboarding-skip-{:?}",
                            self.current
                        )))
                        .a11y_button(skip.text)
                        .a11y_language(skip.locale)
                        .mt_5()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .text_color(colors.muted_foreground)
                        .cursor_pointer()
                        .hover({
                            let foreground = colors.foreground;
                            move |style| style.text_color(foreground)
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.skip(cx)))
                        .child(skip.text)
                        .child(icon(
                            "product/ArrowRight01Icon.svg",
                            12.,
                            colors.muted_foreground,
                        )),
                )
            });
        crate::ui::motion::enter(step, column)
    }

    /// Every step with its number, in a hairline list, so the whole path is visible at once.
    /// The four steps as a strip of segments. The open step's rule is in the accent.
    fn step_list(&self, colors: &Theme, cx: &App) -> Div {
        div()
            .flex()
            .gap_4()
            .children(self.steps.iter().enumerate().map(|(index, step)| {
                let status = section(self.steps, *step, self.current);
                let done = status == Some(Section::Completed);
                let active = status == Some(Section::Active);
                // A skipped step keeps its name and says so, without a tick, until it is done
                // after all.
                let skipped = done
                    && match step {
                        Step::Login => self.state.skipped_login && !self.state.signed_in,
                        Step::Calendar => {
                            self.state.skipped_calendar && self.state.enabled_calendars == 0
                        }
                        _ => false,
                    };
                let label = step_label(*step);
                div()
                    .flex_1()
                    .min_w_0()
                    .pt_2()
                    .border_t_2()
                    .border_color(if active {
                        colors.primary
                    } else {
                        colors.border
                    })
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            // A finished step's tick takes the number's place, so names fit.
                            .child(if done && !skipped {
                                let step = *step;
                                let tick = div()
                                    .debug_selector(move || format!("onboarding-tick-{step:?}"));
                                tick.w(px(16.)).flex_none().child(icon(
                                    "product/CheckIcon.svg",
                                    13.,
                                    colors.success,
                                ))
                            } else {
                                text(13., 18.)
                                    .w(px(16.))
                                    .flex_none()
                                    .font_features(crate::ui::theme::tabular_figures())
                                    .text_color(if active {
                                        colors.primary
                                    } else {
                                        colors.muted_foreground
                                    })
                                    .child(format!("{:02}", index + 1))
                            })
                            .child(
                                text(13., 18.)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(active, |label| {
                                        label.font_weight(crate::ui::theme::MEDIUM)
                                    })
                                    .text_color(if active || done {
                                        colors.foreground
                                    } else {
                                        colors.muted_foreground
                                    })
                                    .child(i18n::t(label, cx)),
                            ),
                    )
                    .when(skipped, |cell| {
                        let step = *step;
                        cell.child(
                            text(12., 16.)
                                .debug_selector(move || format!("onboarding-skipped-{step:?}"))
                                .text_color(colors.muted_foreground)
                                .child(i18n::t("Skipped", cx)),
                        )
                    })
            }))
    }

    /// "Browser didn't open? Open sign-in": a click reopens the waiting sign-in page, as a
    /// second click on the sign-in button does.
    fn sign_in_fallback(&self, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let foreground = colors.foreground;
        let locale = i18n::current_locale(cx);
        text(13., 18.)
            .max_w(px(520.))
            .flex()
            .flex_wrap()
            .text_color(colors.muted_foreground)
            .children(
                i18n::rich_segments(i18n::t("Browser didn't open? <0>Open sign-in</0>", cx))
                    .into_iter()
                    .map(|segment| match segment {
                        i18n::RichSegment::Text(text) => div().child(text).into_any_element(),
                        i18n::RichSegment::Tagged { index, text } => div()
                            .id(("onboarding-sign-in-fallback", index))
                            .a11y_link(text.clone())
                            .a11y_language(locale)
                            .underline()
                            .cursor_pointer()
                            .hover(move |style| style.text_color(foreground))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.sign_in(cx)))
                            .child(text)
                            .into_any_element(),
                    }),
            )
    }

    fn permissions(&self, colors: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let macos = cfg!(target_os = "macos");
        let row = |permission: Permission,
                   name: &'static str,
                   detail: &'static str,
                   path: &'static str,
                   cx: &mut Context<Self>| {
            let access = match permission {
                Permission::Microphone => self.state.microphone,
                Permission::SystemAudio => self.state.system_audio,
                _ => self.state.accessibility,
            };
            let authorized = access == Access::Authorized;
            let pending = self.state.pending == Some(permission);
            let restart = permission == Permission::SystemAudio && self.state.system_audio_restart;
            let action = i18n::t_resolved(
                match permission_action(permission, access, macos) {
                    _ if restart => "Restart Takeaway",
                    PermissionAction::Request => "Allow",
                    PermissionAction::OpenSettings => "Open System Settings",
                },
                cx,
            );
            let name = i18n::t_resolved(name, cx);
            div()
                .flex()
                .items_center()
                .gap_4()
                .py_3()
                .border_b_1()
                .border_color(colors.border)
                .child(icon(path, 18., colors.foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            text(14., 20.)
                                .font_weight(crate::ui::theme::MEDIUM)
                                .child(name.text),
                        )
                        .child(
                            text(13., 18.)
                                .text_color(colors.muted_foreground)
                                .child(i18n::t(detail, cx)),
                        ),
                )
                .child(if authorized {
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(icon("product/CheckIcon.svg", 14., colors.success))
                        .child(
                            text(13., 18.)
                                .text_color(colors.success)
                                .child(i18n::t("Allowed", cx)),
                        )
                        .into_any_element()
                } else {
                    primary_button(
                        SharedString::from(format!("onboarding-permission-{}", permission.id())),
                        colors,
                    )
                    .h(px(32.))
                    .px_4()
                    .text_size(px(13.))
                    .a11y_button(format!("{} {}", action.text, name.text))
                    .a11y_disabled_language(pending, action.locale)
                    .when(pending, |button| {
                        button.opacity(0.7).child(spinner(
                            SharedString::from(format!(
                                "onboarding-permission-{}-spinner",
                                permission.id()
                            )),
                            14.,
                            colors.primary_foreground,
                        ))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if restart {
                            super::restart_now(cx);
                        } else {
                            this.act_on_permission(permission, cx)
                        }
                    }))
                    .child(action.text)
                    .into_any_element()
                })
        };
        div()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(colors.border)
            .child(row(
                Permission::Microphone,
                "Microphone",
                "Your voice. Takeaway needs this one.",
                "product/Mic01Icon.svg",
                cx,
            ))
            .child(row(
                Permission::SystemAudio,
                "System audio",
                "Recommended. Adds everyone else on the call.",
                "product/VolumeHighIcon.svg",
                cx,
            ))
            .child(row(
                Permission::Accessibility,
                "Accessibility",
                "Recommended. Adds the meeting controls and the visible chat.",
                "product/Cursor01Icon.svg",
                cx,
            ))
            .child(
                text(13., 18.)
                    .mt_4()
                    .text_color(colors.muted_foreground)
                    .child(i18n::t(
                        "Tell people on the call when you record them. Some places require their consent.",
                        cx,
                    )),
            )
            // Only the microphone is required; all three allowed still moves on by itself.
            .when(self.state.microphone == Access::Authorized, |column| {
                let next = i18n::t_resolved("Continue", cx);
                column.child(
                    div().mt_5().flex().child(
                        primary_button("onboarding-permissions-continue", colors)
                            .a11y_button(next.text)
                            .a11y_language(next.locale)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.advance(cx)))
                            .child(next.text),
                    ),
                )
            })
            .into_any_element()
    }

    /// The one visible calendar line under the sign-in buttons and the popover behind its (i).
    /// The popover opens beside the line so the Terms line below is never covered.
    fn google_disclosure(&self, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let label = i18n::t_resolved("More about this", cx);
        let open = self.show_signin_info;
        let popover = open.then(|| {
            div()
                .absolute()
                .top(px(-8.))
                .left(relative(1.))
                .ml_6()
                .child(deferred(
                    anchored().child(
                        div()
                            .id("onboarding-sign-in-info")
                            .occlude()
                            .w(px(300.))
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .rounded(radius::LG)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.card)
                            .text_color(colors.foreground)
                            .shadow_md()
                            .child(
                                text(12., 17.)
                                    .child(i18n::t(GOOGLE_SIGN_IN_DISCLOSURE, cx)),
                            )
                            .child(linked_line(
                                "onboarding-google-disclosure",
                                "<0>How we use it</0>",
                                &[GOOGLE_DATA_URL],
                                colors,
                                cx,
                            ))
                            .when(crate::product::platform::configured(), |column| {
                                column.child(
                                    div()
                                        .pt_2()
                                        .border_t_1()
                                        .border_color(colors.border)
                                        .child(
                                            text(12., 17.)
                                                .text_color(colors.muted_foreground)
                                                .child(i18n::t(
                                                    "Your browser opens to sign in. If we email you a link, open it on this Mac.",
                                                    cx,
                                                )),
                                        ),
                                )
                            }),
                    ),
                ))
        });
        div()
            .relative()
            .flex()
            .items_center()
            .gap_2()
            .child(
                text(13., 18.)
                    .text_color(colors.muted_foreground)
                    .child(i18n::t(
                        "Google sign-in also shares your calendar, read-only.",
                        cx,
                    )),
            )
            .child(
                div()
                    .id("onboarding-sign-in-info-toggle")
                    .a11y_button(label.text)
                    .a11y_language(label.locale)
                    .flex_none()
                    .cursor_pointer()
                    .opacity(if open { 1. } else { 0.7 })
                    .hover(|style| style.opacity(1.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.show_signin_info = !this.show_signin_info;
                        cx.notify();
                    }))
                    .child(icon("InfoIcon.svg", 14., colors.muted_foreground)),
            )
            .children(popover)
    }

    fn login(&self, colors: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if !self.state.signed_in {
            let get_started = i18n::t_resolved("Continue with email", cx);
            let google = i18n::t_resolved("Continue with Google", cx);
            let accent = colors.accent;
            return div()
                .flex()
                .flex_col()
                .items_start()
                .gap_4()
                .child(
                    div().flex().flex_wrap().gap_3().child(
                    button("onboarding-sign-in-google")
                        .py_2()
                        .gap_2()
                        .border_1()
                        .border_color(colors.input)
                        .bg(colors.card)
                        .text_color(colors.foreground)
                        .hover(move |style| style.bg(accent))
                        .a11y_button(google.text)
                        .a11y_language(google.locale)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.sign_in_with(Some("google"), cx)
                        }))
                        .child(
                            gpui::svg()
                                .path("editor/GoogleLogo.svg")
                                .size(px(16.))
                                .text_color(colors.foreground),
                        )
                        .child(google.text),
                    ).child(
                    primary_button("onboarding-sign-in", colors)
                        .a11y_button(get_started.text)
                        .a11y_language(get_started.locale)
                        .py_2()
                        .when(self.state.signing_in, |button| {
                            button.opacity(0.7).child(spinner(
                                "onboarding-sign-in-spinner",
                                14.,
                                colors.primary_foreground,
                            ))
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.sign_in(cx)))
                        .child(get_started.text),
                ))
                // Google's policy: say the calendar is read before it's asked. One short line is
                // always in view; the full disclosure is one click away in the popover beside it.
                .child(self.google_disclosure(colors, cx))
                // The platform asks for one Allow click in the browser on every sign-in. While
                // waiting, the line and the way to reopen the page stay on the screen.
                .when(
                    crate::product::platform::configured() && self.state.signing_in,
                    |column| {
                        column
                            .child(
                                text(13., 18.).text_color(colors.muted_foreground).child(i18n::t(
                                    "Waiting for your browser. Press Allow there to finish. If we email you a link, open it on this Mac.",
                                    cx,
                                )),
                            )
                            // The browser may not have come forward, so the page can be opened again by hand.
                            .child(self.sign_in_fallback(colors, cx))
                    },
                )
                .child(linked_line(
                    "onboarding-legal",
                    "By continuing, you agree to the <0>Terms</0> and <1>Privacy policy</1>.",
                    &[TERMS_URL, PRIVACY_URL],
                    colors,
                    cx,
                ))
                .child(
                    text(12., 16.)
                        .text_color(colors.muted_foreground)
                        .child(i18n::t("Powered by The Convenience Store", cx)),
                )
                .into_any_element();
        }
        // A small or refused trial: hosted plans are the path, with an easy way on.
        if let Some(phase @ (TrialPhase::Small | TrialPhase::NoTrial(_))) =
            self.state.trial.as_ref()
        {
            let small = *phase == TrialPhase::Small;
            let (first, second) = if small {
                ("Add work or school email", "Keep going")
            } else {
                ("See plans", "Keep going")
            };
            let first = i18n::t_resolved(first, cx);
            let second = i18n::t_resolved(second, cx);
            return div()
                .flex()
                .flex_col()
                .items_start()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .child(
                            primary_button("onboarding-trial-first", colors)
                                .a11y_button(first.text)
                                .a11y_language(first.locale)
                                .py_2()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    if small {
                                        this.grow_trial(cx)
                                    } else {
                                        this.checkout(cx)
                                    }
                                }))
                                .child(first.text),
                        )
                        .child(
                            button("onboarding-trial-second")
                                .py_2()
                                .border_1()
                                .border_color(colors.input)
                                .bg(colors.card)
                                .text_color(colors.foreground)
                                .hover({
                                    let accent = colors.accent;
                                    move |style| style.bg(accent)
                                })
                                .a11y_button(second.text)
                                .a11y_language(second.locale)
                                .on_click(
                                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.advance(cx)
                                    }),
                                )
                                .child(second.text),
                        ),
                )
                .into_any_element();
        }
        // Signed in: one calm line saying what they have, and the way on.
        let status = match self.state.trial.as_ref() {
            None => Some(i18n::t("Signed in", cx).into()),
            Some(TrialPhase::Started { days: Some(days) }) => {
                Some(crate::product::trial::until_line((*days).into(), cx))
            }
            _ => None,
        };
        if let Some(status) = status {
            let next = i18n::t_resolved("Continue", cx);
            let plan = i18n::t_resolved("Choose a plan", cx);
            return div()
                .flex()
                .flex_col()
                .items_start()
                .gap_5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(
                            "product/CheckmarkCircle02Icon.svg",
                            16.,
                            colors.success,
                        ))
                        .child(text(14., 20.).text_color(colors.foreground).child(status)),
                )
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .child(
                            primary_button("onboarding-signed-in-continue", colors)
                                .a11y_button(next.text)
                                .a11y_language(next.locale)
                                .py_2()
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.advance(cx)),
                                )
                                .child(next.text),
                        )
                        // Ready to pay? No need to wait out the trial.
                        .child(
                            button("onboarding-signed-in-plan")
                                .py_2()
                                .border_1()
                                .border_color(colors.input)
                                .bg(colors.card)
                                .text_color(colors.foreground)
                                .hover({
                                    let accent = colors.accent;
                                    move |style| style.bg(accent)
                                })
                                .a11y_button(plan.text)
                                .a11y_language(plan.locale)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.checkout(cx)),
                                )
                                .child(plan.text),
                        ),
                )
                .into_any_element();
        }
        let Some(phase) = self.state.trial.as_ref() else {
            return div().into_any_element();
        };
        if *phase == TrialPhase::Checkout {
            let choose = i18n::t_resolved("Choose a plan", cx);
            return div()
                .flex()
                .flex_col()
                .items_start()
                .gap_4()
                .child(step_row(
                    "trial-signed-in",
                    StepStatus::Done,
                    i18n::t("Signed in", cx),
                    colors,
                ))
                .child(
                    primary_button("onboarding-checkout", colors)
                        .a11y_button(choose.text)
                        .a11y_language(choose.locale)
                        .py_2()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.checkout(cx)))
                        .child(choose.text),
                )
                .into_any_element();
        }
        let label = match phase {
            TrialPhase::AlreadyPaid => "You have an active plan",
            TrialPhase::Started { .. } => "Trial started",
            TrialPhase::Checkout
            | TrialPhase::NotEligible
            | TrialPhase::Small
            | TrialPhase::NoTrial(_) => "Continuing without trial",
        };
        let started = matches!(phase, TrialPhase::Started { .. });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .when(!started, |rows| {
                rows.child(step_row(
                    "trial-signed-in",
                    StepStatus::Done,
                    i18n::t("Signed in", cx),
                    colors,
                ))
            })
            .child(step_row(
                "trial-phase",
                StepStatus::Done,
                i18n::t(label, cx),
                colors,
            ))
            .into_any_element()
    }

    fn calendar(&self, colors: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let outline = |id: &'static str| {
            let accent = colors.accent;
            button(id)
                .w_full()
                .justify_center()
                .gap_3()
                .border_1()
                .border_color(colors.border)
                .bg(colors.card)
                .text_color(colors.foreground)
                .hover(move |style| style.bg(accent))
        };
        let apple_authorized = self.state.calendar == Access::Authorized;
        let apple_pending = self.state.pending == Some(Permission::Calendar);
        let apple_a11y = i18n::t_resolved(
            if apple_authorized {
                "Apple Calendar connected"
            } else {
                "Connect Apple Calendar"
            },
            cx,
        );
        let continue_label = i18n::t_resolved("Continue", cx);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_stretch()
                    .gap_3()
                    .when(cfg!(target_os = "macos"), |row| {
                        row.child(
                            div().flex().flex_1().min_w(px(224.)).child(
                                outline("onboarding-calendar-apple")
                                    .a11y_button(apple_a11y.text)
                                    .a11y_disabled_language(apple_pending, apple_a11y.locale)
                                    .when(apple_pending, |button| button.opacity(0.6))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.connect_apple(cx)
                                    }))
                                    // Apple's rules keep its logo off third-party buttons.
                                    .child(
                                        gpui::svg()
                                            .path("editor/Calendar04Icon.svg")
                                            .size(px(20.))
                                            .text_color(colors.foreground),
                                    )
                                    .child(i18n::t(
                                        if apple_authorized {
                                            "Apple Calendar connected"
                                        } else {
                                            "Connect Apple Calendar"
                                        },
                                        cx,
                                    )),
                            ),
                        )
                    })
                    .when(self.state.signed_in && !self.state.google_off, |row| {
                        let google_connected = self
                            .state
                            .calendars
                            .iter()
                            .any(|row| &*row.provider == "google");
                        let google = i18n::t_resolved(
                            if google_connected {
                                "Google Calendar connected"
                            } else {
                                "Connect Google Calendar"
                            },
                            cx,
                        );
                        row.child(
                            div().flex().flex_1().min_w(px(224.)).child(
                                outline("onboarding-calendar-google")
                                    .a11y_button(google.text)
                                    .a11y_language(google.locale)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.connect_google(cx)
                                    }))
                                    .child(
                                        gpui::svg()
                                            .path("editor/GoogleLogo.svg")
                                            .size(px(20.))
                                            .text_color(colors.foreground),
                                    )
                                    .child(google.text),
                            ),
                        )
                    })
                    .when(self.state.signed_in && self.state.outlook_offered, |row| {
                        let outlook = i18n::t_resolved("Connect Outlook calendar", cx);
                        row.child(
                            div().flex().flex_1().min_w(px(224.)).child(
                                outline("onboarding-calendar-outlook")
                                    .a11y_button(outlook.text)
                                    .a11y_language(outlook.locale)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.connect_outlook(cx)
                                    }))
                                    .child(
                                        gpui::svg()
                                            .path("editor/Calendar04Icon.svg")
                                            .size(px(20.))
                                            .text_color(colors.foreground),
                                    )
                                    .child(outlook.text),
                            ),
                        )
                    }),
            )
            .when(self.state.signed_in && !self.state.google_off, |column| {
                column.child(
                    text(13., 18.)
                        .max_w(px(520.))
                        .text_color(colors.muted_foreground)
                        .child(i18n::t(GOOGLE_CALENDAR_DISCLOSURE, cx)),
                )
            })
            .when(
                self.state.enabled_calendars > 0 || apple_authorized || self.state.connect_opened,
                |column| {
                    // The button keeps its own width in the column.
                    column.child(
                        div().flex().child(
                            primary_button("onboarding-calendar-continue", colors)
                                .a11y_button(continue_label.text)
                                .a11y_language(continue_label.locale)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.advance(cx)),
                                )
                                .child(continue_label.text),
                        ),
                    )
                },
            )
            .when(self.state.troubleshooting && !apple_authorized, |column| {
                column.child(self.troubleshooting(colors, cx))
            })
            .into_any_element()
    }

    /// The troubleshooting links; the native permission service has no reset.
    fn troubleshooting(&self, colors: &Theme, cx: &mut Context<Self>) -> Div {
        let foreground = colors.foreground;
        let link = |id: &'static str, label: &'static str, cx: &App| {
            let resolved = i18n::t_resolved(label, cx);
            div()
                .id(id)
                .a11y_button(resolved.text)
                .a11y_language(resolved.locale)
                .underline()
                .cursor_pointer()
                .hover(move |style| style.text_color(foreground))
                .child(resolved.text)
        };
        let row = text(14., 20.).text_color(colors.muted_foreground);
        if !self.troubleshooting_actions {
            return row.child(
                link("onboarding-calendar-trouble", "Having trouble?", cx).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.troubleshooting_actions = true;
                        cx.notify();
                    },
                )),
            );
        }
        row.flex()
            .flex_wrap()
            .gap_1()
            .child(i18n::t("You can", cx))
            .child(
                link("onboarding-calendar-request", "Request", cx).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        if this.live && this.state.pending.is_none() {
                            this.request_calendar(cx)
                        }
                    },
                )),
            )
            .child(i18n::t("or", cx))
            .child(link("onboarding-calendar-open", "Open", cx).on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.open_calendar_settings(cx)),
            ))
            .child(i18n::t("permission panel.", cx))
            .child(
                link("onboarding-calendar-back", "Back", cx).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.troubleshooting_actions = false;
                        cx.notify();
                    },
                )),
            )
    }

    fn finish_section(&self, colors: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let open_takeaway = i18n::t_resolved("Open Takeaway", cx);
        let consent_label = i18n::t_resolved("Share error reports and usage data", cx);
        let consent_detail = i18n::t_resolved(
            "Helps us fix bugs. Never your meetings. Change it any time in Settings.",
            cx,
        );
        let checked = self.state.share_error_reports_and_usage;
        let consent = crate::telemetry::can_share_usage().then(|| {
            div()
                .id("onboarding-consent")
                .a11y_checkbox(consent_label.text, checked)
                .aria_description(consent_detail.text)
                .a11y_language(consent_label.locale)
                .flex()
                .items_start()
                .gap_2()
                .when(self.state.finishing, |row| row.opacity(0.5))
                .when(!self.state.finishing, |row| {
                    row.cursor_pointer()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.state.share_error_reports_and_usage =
                                !this.state.share_error_reports_and_usage;
                            cx.notify();
                        }))
                })
                .child(
                    div()
                        .mt(px(2.))
                        .size(px(16.))
                        .flex_none()
                        .rounded(radius::SM)
                        .flex()
                        .items_center()
                        .justify_center()
                        .map(|control| {
                            if checked {
                                control.bg(colors.primary).child(icon(
                                    "product/CheckIcon.svg",
                                    12.,
                                    colors.primary_foreground,
                                ))
                            } else {
                                control
                                    .border_1()
                                    .border_color(colors.input)
                                    .bg(colors.background)
                            }
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            text(14., 20.)
                                .font_weight(crate::ui::theme::MEDIUM)
                                .child(consent_label.text),
                        )
                        .child(
                            text(13., 18.)
                                .text_color(colors.muted_foreground)
                                .child(consent_detail.text),
                        ),
                )
                .into_any_element()
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_3()
            .when_some(consent, |column, consent| column.child(consent))
            .child(
                primary_button("onboarding-finish", colors)
                    .a11y_button(open_takeaway.text)
                    .a11y_language(open_takeaway.locale)
                    .when(self.state.finishing, |button| {
                        button.opacity(0.7).child(spinner(
                            "onboarding-finish-spinner",
                            16.,
                            colors.primary_foreground,
                        ))
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.finish(cx)))
                    .child(open_takeaway.text),
            )
            .when(self.state.finish_failed, |column| {
                column.child(
                    text(14., 20.)
                        .text_color(colors.destructive)
                        .child(i18n::t("Couldn't open Takeaway. Please try again.", cx)),
                )
            })
            .into_any_element()
    }
}

impl Render for OnboardingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let (heading, content) = match self.current {
            Step::Permissions => (
                Heading {
                    title: "Let Takeaway listen",
                    why: i18n::t(
                        "Allow the microphone to start. The other two are recommended.",
                        cx,
                    ),
                    detail: None,
                    skippable: false,
                },
                self.permissions(&colors, cx),
            ),
            Step::Login => (
                if self.state.signed_in {
                    Heading {
                        title: tier_screen(self.state.trial.as_ref())
                            .map_or("You're in", |(title, _)| title),
                        why: i18n::t(signed_in_why(self.state.trial.as_ref()), cx),
                        detail: None,
                        skippable: false,
                    }
                } else {
                    Heading {
                        title: "Sign in to Takeaway",
                        why: i18n::t(
                            "Your transcripts and notes are written for you, free during your trial.",
                            cx,
                        ),
                        detail: Some(if crate::product::account::required(cx) {
                            "Your audio goes to our servers and the speech and AI providers we use, and is deleted once it's transcribed. Prefer your own keys? Add them in Settings once you're in."
                        } else {
                            "Your audio goes to our servers and the speech and AI providers we use, and is deleted once it's transcribed. Prefer your own keys? Skip this step and add them in Settings."
                        }),
                        skippable: !crate::product::account::required(cx),
                    }
                },
                self.login(&colors, cx),
            ),
            Step::Calendar => (
                Heading {
                    title: "Connect your calendar",
                    why: i18n::t(
                        "Takeaway reminds you when a meeting starts and names the note after it.",
                        cx,
                    ),
                    detail: None,
                    skippable: self.state.calendar != Access::Authorized
                        && !self
                            .state
                            .calendars
                            .iter()
                            .any(|row| &*row.provider == "google"),
                },
                self.calendar(&colors, cx),
            ),
            Step::Final => (
                Heading {
                    title: "You're ready",
                    why: i18n::t(
                        if self.state.signed_in {
                            "Press Record when a meeting starts. Takeaway writes the full transcript, a clean copy and a summary."
                        } else {
                            "Press Record when a meeting starts. Sign in or add your own keys in Settings to get transcripts and notes."
                        },
                        cx,
                    ),
                    detail: None,
                    skippable: false,
                },
                self.finish_section(&colors, cx),
            ),
        };
        let open_step = self.open_step(heading, content, &colors, cx);
        div()
            .id("onboarding")
            .size_full()
            .flex()
            .overflow_hidden()
            .bg(colors.background)
            .text_color(colors.foreground)
            .font_family(system_font(cx))
            // The painting, full height, beside flat paper. Sign-in is a step, so it has the same
            // layout: the image on the left and the options on the right.
            .when_some(crate::product::art::ONBOARDING.as_ref(), |row, art| {
                row.child(
                    div()
                        .w(gpui::relative(0.4))
                        .h_full()
                        .flex_none()
                        .overflow_hidden()
                        .child(crate::product::art::panel(art)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .relative()
                    .pt(crate::zoom::below_window_buttons(cx))
                    .flex()
                    .flex_col()
                    .child(crate::zoom::drag_band(cx))
                    .child(
                        div()
                            .id("onboarding-sections")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px_10()
                            .pt(px(40.))
                            .pb_8()
                            .child(
                                div()
                                    .max_w(px(640.))
                                    .mx_auto()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        gpui::svg()
                                            .path("product/TakeawayMark.svg")
                                            .size(px(20.))
                                            .text_color(colors.primary),
                                    )
                                    .child(
                                        text(17., 22.)
                                            .font_weight(crate::ui::theme::MEDIUM)
                                            .child("Takeaway"),
                                    ),
                            )
                            .child(
                                text(15., 22.)
                                    .max_w(px(640.))
                                    .mx_auto()
                                    .mt_2()
                                    .text_color(colors.muted_foreground)
                                    .child(i18n::t(
                                        if self.steps.len() > 1 {
                                            "A few short steps, then your first meeting."
                                        } else {
                                            "Your notes are right where you left them."
                                        },
                                        cx,
                                    )),
                            )
                            .child(div().mt_10().max_w(px(640.)).mx_auto().child(open_step)),
                    )
                    .when(self.steps.len() > 1, |column| {
                        column.child(
                            div().px_10().pb_6().child(
                                div()
                                    .max_w(px(640.))
                                    .mx_auto()
                                    .child(self.step_list(&colors, cx)),
                            ),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_running_trial_is_called_a_trial() {
        assert!(signed_in_why(Some(&TrialPhase::Started { days: Some(14) })).contains("trial"));
        for phase in [TrialPhase::AlreadyPaid, TrialPhase::NotEligible] {
            assert!(!signed_in_why(Some(&phase)).contains("trial"), "{phase:?}");
        }
        assert!(!signed_in_why(None).contains("trial"));
        assert_eq!(
            signed_in_why(Some(&TrialPhase::Small)),
            "Five free hours are ready. Add a work or school email and get thirty."
        );
        let used = TrialPhase::NoTrial(crate::product::account::NoTrial::Used);
        assert_eq!(
            tier_screen(Some(&used)).map(|(title, _)| title),
            Some("This Mac or email already had a free trial")
        );
        assert_eq!(tier_screen(Some(&TrialPhase::AlreadyPaid)), None);
    }
    struct ConsentHost {
        view: gpui::Entity<OnboardingView>,
    }

    impl Render for ConsentHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    #[gpui::test]
    fn keyless_build_shows_no_setup_consent_box(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = desktop_runtime::RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("onboarding-ui.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let nav_runtime = runtime.clone();
        let window = crate::ui::a11y::TestA11yWindow::open(
            gpui::size(px(900.), px(620.)),
            |cx| {
                cx.set_global(crate::i18n::LocaleState::new("en"));
                cx.set_global(crate::product::onboarding::OnboardingPreview {
                    step: Some(Step::Final),
                    state: crate::product::onboarding::State::default(),
                });
            },
            move |window, cx| {
                let view = cx.new(|cx| {
                    OnboardingView::new(
                        std::sync::Arc::new(crate::product::services::UnavailableServices),
                        nav_runtime.clone(),
                        false,
                        window,
                        cx,
                    )
                });
                ConsentHost { view }
            },
        );
        let tree = window.draw_tree();
        assert!(
            tree.try_find(gpui::Role::CheckBox, "Share error reports and usage data")
                .is_none(),
            "a build without a key shows no setup consent box"
        );
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
