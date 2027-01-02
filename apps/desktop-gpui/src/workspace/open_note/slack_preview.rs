//! The Send to Slack and Send to Zapier window: exactly what will be posted, and nothing leaves until Send.

use desktop_runtime::RuntimeHandle;
use gpui::{
    Context, EventEmitter, FocusHandle, MouseButton, Render, SharedString, Window, div, point,
    prelude::*, px,
};

use super::follow_up::{Section, joined};
use crate::application::toasts;
use crate::product::local::connections::{self, Delivery, Service};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{MEDIUM, SERIF, SERIF_WEIGHT, Theme, radius, theme};

pub enum SlackPreviewEvent {
    Close,
}

pub struct SlackPreview {
    service: Service,
    runtime: RuntimeHandle,
    title: String,
    notes: Vec<Section>,
    steps: Vec<String>,
    include_notes: bool,
    include_steps: bool,
    sending: bool,
    /// The last send got no clear answer: this window offers no second one.
    unclear: bool,
    /// The note these words are from.
    pub(super) note: Option<desktop_runtime::SessionId>,
    focus: FocusHandle,
    /// The controls in the order Tab visits them.
    notes_focus: FocusHandle,
    steps_focus: FocusHandle,
    cancel_focus: FocusHandle,
    send_focus: FocusHandle,
}

impl EventEmitter<SlackPreviewEvent> for SlackPreview {}

impl SlackPreview {
    pub fn new(
        service: Service,
        runtime: RuntimeHandle,
        title: String,
        notes: Vec<Section>,
        steps: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            service,
            runtime,
            title,
            notes,
            include_steps: !steps.is_empty(),
            steps,
            include_notes: true,
            sending: false,
            unclear: false,
            note: None,
            focus,
            notes_focus: cx.focus_handle().tab_stop(true),
            steps_focus: cx.focus_handle().tab_stop(true),
            cancel_focus: cx.focus_handle().tab_stop(true),
            send_focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// The heading for the next steps, when they are going.
    fn steps_heading(&self, cx: &gpui::App) -> Option<SharedString> {
        (self.include_steps && !self.steps.is_empty())
            .then(|| crate::i18n::t("Next steps", cx).to_owned().into())
    }

    /// What Send posts, matching what the window shows.
    pub(super) fn message(&self, cx: &gpui::App) -> String {
        // Slack reads *bold*; Zapier takes plain text.
        let bold = |words: &str| match self.service {
            Service::Slack => format!("*{words}*"),
            Service::Zapier => words.to_owned(),
        };
        let mut parts = Vec::new();
        if !self.title.is_empty() {
            parts.push(bold(&self.title));
        }
        if self.include_notes {
            let notes: Vec<_> = self
                .notes
                .iter()
                .map(|(heading, body)| {
                    let heading = match self.service {
                        // A star of its own would end Slack's bold early.
                        Service::Slack => heading.replace('*', ""),
                        Service::Zapier => heading.clone(),
                    };
                    let heading = if heading.is_empty() {
                        heading
                    } else {
                        bold(&heading)
                    };
                    (heading, body.clone())
                })
                .collect();
            parts.push(joined(&notes));
        }
        if let Some(heading) = self.steps_heading(cx) {
            parts.push(format!("{}\n• {}", bold(&heading), self.steps.join("\n• ")));
        }
        parts.join("\n\n")
    }

    /// Tab stays inside the window, over the controls it shows.
    fn tab(&self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let steps = (!self.steps.is_empty()).then_some(&self.steps_focus);
        let stops: Vec<_> = [
            Some(&self.notes_focus),
            steps,
            Some(&self.cancel_focus),
            Some(&self.send_focus),
        ]
        .into_iter()
        .flatten()
        .collect();
        let at = stops.iter().position(|stop| stop.is_focused(window));
        let next = match at {
            Some(at) if back => (at + stops.len() - 1) % stops.len(),
            Some(at) => (at + 1) % stops.len(),
            None if back => stops.len() - 1,
            None => 0,
        };
        stops[next].focus(window, cx);
    }

    fn nothing_chosen(&self) -> bool {
        !self.include_notes && !(self.include_steps && !self.steps.is_empty())
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if !self.sending {
            cx.emit(SlackPreviewEvent::Close);
        }
    }

    pub(super) fn send(&mut self, cx: &mut Context<Self>) {
        if self.sending || self.unclear || self.nothing_chosen() {
            return;
        }
        let text = self.message(cx);
        let service = self.service;
        let Ok(reply) = self
            .runtime
            .submit(move |_| async move { connections::send(service, &text).await })
        else {
            return;
        };
        self.sending = true;
        cx.notify();
        let (runtime, note) = (self.runtime.clone(), self.note.clone());
        cx.spawn(async move |this, cx| {
            let result = reply.receive().await;
            if matches!(result, Ok(Delivery::Sent))
                && let Some(note) = note
            {
                use crate::product::local::getting_started::{Shared, mark_shared};
                let _ = mark_shared(&runtime, &note, Shared::Sent).await;
            }
            // Told through the app: the answer matters even if this window is already gone.
            cx.update(|cx| match &result {
                Ok(Delivery::Sent) => toasts::success(
                    match service {
                        Service::Slack => "Sent to Slack",
                        Service::Zapier => "Sent to Zapier",
                    },
                    cx,
                ),
                Ok(Delivery::Unclear) => toasts::error(
                    match service {
                        Service::Slack => {
                            "Slack may have it. Check the channel before sending again."
                        }
                        Service::Zapier => "Zapier may have it. Check there before sending again.",
                    },
                    cx,
                ),
                // The service's own words, which never carry the link.
                Err(error) => toasts::error(error.to_string(), cx),
            });
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                match result {
                    Ok(Delivery::Sent) => cx.emit(SlackPreviewEvent::Close),
                    Ok(Delivery::Unclear) => this.unclear = true,
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn include(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        focus: &FocusHandle,
        toggle: fn(&mut Self),
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let label = crate::i18n::t_resolved(label, cx);
        div()
            .id(id)
            .a11y_checkbox(label.text, checked)
            .a11y_language(label.locale)
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(radius::SM)
            .border_1()
            .border_color(gpui::transparent_black())
            .focus(|style| style.border_color(colors.primary))
            .cursor_pointer()
            .a11y_keyboard_activate(focus, cx, move |this, _, cx| {
                toggle(this);
                cx.notify();
            })
            .child(
                div()
                    .size(px(13.))
                    .rounded(radius::SM)
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(colors.input)
                    .when(checked, |mark| {
                        mark.border_color(colors.primary).bg(colors.primary).child(
                            gpui::svg()
                                .path("editor/CheckIcon.svg")
                                .size(px(11.))
                                .text_color(colors.primary_foreground),
                        )
                    }),
            )
            .child(label.text)
    }
}

impl Render for SlackPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let heading = match self.service {
            Service::Slack => crate::i18n::t_resolved("Send to Slack", cx),
            Service::Zapier => crate::i18n::t_resolved("Send to Zapier", cx),
        };
        let cancel = crate::i18n::t_resolved("Cancel", cx);
        let send = crate::i18n::t_resolved("Send", cx);
        let blocked = self.sending || self.unclear || self.nothing_chosen();
        let preview = div()
            .id("slack-preview-text")
            .h(px(258.))
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .rounded(radius::LG)
            .border_1()
            .border_color(colors.border)
            .text_sm()
            .when(!self.title.is_empty(), |view| {
                view.child(div().font_weight(MEDIUM).child(self.title.clone()))
            })
            .when(self.include_notes, |view| {
                view.children(self.notes.iter().map(|(heading, body)| {
                    div()
                        .flex()
                        .flex_col()
                        .when(!heading.is_empty(), |section| {
                            section.child(div().font_weight(MEDIUM).child(heading.clone()))
                        })
                        .child(body.clone())
                }))
            })
            .when_some(self.steps_heading(cx), |view, steps_heading| {
                view.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().font_weight(MEDIUM).child(steps_heading))
                        .children(
                            self.steps
                                .iter()
                                .map(|step| div().child(format!("• {step}"))),
                        ),
                )
            });
        let button = |id: &'static str| {
            div()
                .id(id)
                .h(px(32.))
                .w(px(81.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius::CONTROL)
                .border_1()
                .text_sm()
        };
        let card = div()
            .id("slack-preview")
            .w(px(442.))
            .occlude()
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .rounded(radius::XL)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .font_family(SERIF)
                    .font_weight(SERIF_WEIGHT)
                    .text_size(px(22.))
                    .line_height(px(28.))
                    .child(heading.text),
            )
            .child(preview)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(self.include(
                        "slack-notes",
                        "Clean notes",
                        self.include_notes,
                        &self.notes_focus,
                        |this| this.include_notes = !this.include_notes,
                        colors,
                        cx,
                    ))
                    .when(!self.steps.is_empty(), |row| {
                        row.child(self.include(
                            "slack-steps",
                            "Next steps",
                            self.include_steps,
                            &self.steps_focus,
                            |this| this.include_steps = !this.include_steps,
                            colors,
                            cx,
                        ))
                    })
                    .child(crate::i18n::t("The transcript is never sent.", cx)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_3()
                    .child(
                        button("slack-cancel")
                            .a11y_button(cancel.text)
                            .border_color(colors.input)
                            .cursor_pointer()
                            .focus(|style| style.border_color(colors.primary))
                            .a11y_keyboard_activate(&self.cancel_focus, cx, |this, _, cx| {
                                this.close(cx)
                            })
                            .child(cancel.text),
                    )
                    .child(
                        button("slack-send")
                            .a11y_button(send.text)
                            .a11y_disabled(blocked)
                            .border_color(colors.primary)
                            .bg(colors.primary)
                            .text_color(colors.primary_foreground)
                            .when_else(
                                blocked,
                                |view| view.opacity(0.5),
                                |view| view.cursor_pointer(),
                            )
                            .focus(|style| style.border_color(colors.foreground))
                            // `send` itself does nothing while it is blocked.
                            .a11y_keyboard_activate(&self.send_focus, cx, |this, _, cx| {
                                this.send(cx)
                            })
                            .child(send.text),
                    ),
            );
        gpui::deferred(
            gpui::anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("slack-overlay")
                    .a11y_dialog(heading.text)
                    .track_focus(&self.focus)
                    .w(window.viewport_size().width)
                    .h(window.viewport_size().height)
                    .occlude()
                    .bg(crate::workspace::resource_list::scrim(window))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close(cx)),
                    )
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => this.close(cx),
                            "tab" => this.tab(event.keystroke.modifiers.shift, window, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .child(card),
            ),
        )
        .with_priority(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn untitled_notes_start_with_the_text_and_the_keyboard_reaches_every_control(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let notes = vec![(String::new(), "Ship it".to_owned())];
        let (view, cx) = cx.add_window_view(|window, cx| {
            SlackPreview::new(
                Service::Slack,
                runtime.clone(),
                String::new(),
                notes,
                Vec::new(),
                window,
                cx,
            )
        });
        view.read_with(cx, |view, cx| assert_eq!(view.message(cx), "Ship it"));
        cx.run_until_parked();
        // Notes, Cancel, Send and round again; Space unticks the notes.
        cx.simulate_keystrokes("tab tab tab tab");
        crate::ui::a11y::press_and_release(cx, "space");
        view.read_with(cx, |view, _| {
            assert!(!view.include_notes, "it stays unticked")
        });
        crate::ui::a11y::press_and_release(cx, "enter");
        view.read_with(cx, |view, _| assert!(view.include_notes));
    }
}
