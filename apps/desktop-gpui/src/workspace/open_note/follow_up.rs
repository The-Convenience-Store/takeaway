//! The header's Share button: the follow-up email, Slack and Zapier. Each carries the clean notes and next steps, never the transcript or My notes.

use crate::product::local::getting_started::{self, Shared};
use std::{cell::Cell, rc::Rc};

use desktop_runtime::{Result, SessionId};
use gpui::{
    Bounds, Context, FocusHandle, IntoElement, KeyDownEvent, MouseButton, Pixels, Styled, Window,
    canvas, div, prelude::*, px,
};
use serde_json::json;

use super::{
    MenuAction, MenuItem, NoteEvent, NoteTab, NoteView, SessionMode, TabMenu, current_tab,
    slack_preview::{SlackPreview, SlackPreviewEvent},
    stored_markdown,
};
use crate::application::toasts;
use crate::product::local::{
    connections::{Connected, Service},
    export::markdown_to_text,
};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{Theme, radius};
use crate::workspace::navigation::Route;

/// The Share button and its menu, both reachable by keyboard.
pub(super) struct Share {
    focus: FocusHandle,
    pub(super) menu: FocusHandle,
    /// The menu row the arrow keys are on.
    pub(super) index: Option<usize>,
    /// The button's window bounds, so the menu opens under it however it was pressed.
    at: Rc<Cell<Bounds<Pixels>>>,
}

impl Share {
    pub(super) fn new(cx: &mut gpui::App) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            menu: cx.focus_handle(),
            index: None,
            at: Default::default(),
        }
    }
}

/// Everyone on the note, for the draft's To line.
const PEOPLE_SQL: &str = "SELECT COALESCE(NULLIF(h.email, ''), p.email) AS email
    FROM session_participants AS p
    LEFT JOIN humans AS h ON h.id = p.human_id AND h.deleted_at IS NULL
    WHERE p.session_id = ? AND p.deleted_at IS NULL AND p.source <> 'excluded'
    ORDER BY p.created_at, p.id";

/// Open tasks the notes don't list themselves. A summary's tasks are its own checkboxes, so
/// they already travel with the notes; My notes tasks stay private.
const STEPS_SQL: &str = "SELECT text FROM action_items
    WHERE deleted_at IS NULL AND source_type NOT IN ('session_raw_note', 'enhanced_note')
      AND status NOT IN ('done', 'completed')
      AND COALESCE(NULLIF(session_id, ''), NULLIF(source_id, '')) = ?
    ORDER BY created_at, id";

impl NoteView {
    /// The header's Share button, hidden while recording. Its menu is the tab menu's.
    pub(super) fn share_button(
        &self,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        // A narrow window keeps the same rows at the top of "...".
        (self.can_share() && !self.compact_header).then(|| {
            let label = crate::i18n::t_resolved("Share", cx);
            let measured = self.share.at.clone();
            div()
                .id("note-share")
                .debug_selector(|| "note-share".into())
                .a11y_button(label.text)
                .a11y_language(label.locale)
                .h(px(28.))
                .px_3()
                .mr_1()
                .flex()
                .items_center()
                .rounded(radius::CONTROL)
                .border_1()
                .border_color(colors.border)
                .text_sm()
                .cursor_pointer()
                .hover(|style| style.bg(colors.accent))
                .focus(|style| style.border_color(colors.primary))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .a11y_keyboard_activate(&self.share.focus, cx, Self::open_share)
                .child(
                    canvas(|_, _, _| (), move |bounds, (), _, _| measured.set(bounds))
                        .absolute()
                        .size_full(),
                )
                .child(label.text)
        })
    }

    fn can_share(&self) -> bool {
        let recording = matches!(self.mode, SessionMode::Active | SessionMode::Finalizing);
        !recording && self.current.is_some()
    }

    /// Share's rows as the first group of "...", where the header has no room for the button.
    pub(super) fn share_rows(&self, cx: &gpui::App) -> Vec<MenuItem> {
        if !self.compact_header || !self.can_share() {
            return Vec::new();
        }
        self.share_items(cx)
            .into_iter()
            .map(|(label, disabled, _)| {
                let icon = if label == "Email follow-up" {
                    "chat/Mail01Icon.svg"
                } else {
                    "editor/SentIcon.svg"
                };
                MenuItem::new(MenuAction::Share(label), icon, crate::i18n::t(label, cx))
                    .disabled(disabled)
            })
            .collect()
    }

    /// The note's own windows, drawn over it.
    pub(super) fn modals(&self) -> impl Iterator<Item = gpui::AnyView> {
        let export = self.export.as_ref().map(|(modal, _)| modal.clone().into());
        let slack = self.slack.as_ref().map(|(modal, _)| modal.clone().into());
        export.into_iter().chain(slack)
    }

    pub(in crate::workspace) fn share_when_open(&mut self, id: Option<desktop_runtime::SessionId>) {
        self.share_on_open = id;
    }

    #[cfg(test)]
    pub(in crate::workspace) fn share_asked(&self) -> bool {
        self.share_on_open.is_some()
    }

    pub(super) fn share_if_asked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let showing = self.current.as_ref().map(|open| &open.summary.id);
        if self.share_on_open.is_some()
            && showing == self.share_on_open.as_ref()
            && !self.details_pending()
        {
            self.share_on_open = None;
            // The button's place is known only once it has been painted.
            cx.defer_in(window, |this, window, cx| this.open_share(window, cx));
        }
    }

    fn open_share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let button = self.share.at.get();
        let below = gpui::point(button.left(), button.bottom() + px(4.));
        self.tab_menu = Some((below, TabMenu::Share));
        self.share.index = None;
        self.share.menu.focus(window, cx);
        cx.notify();
    }

    /// Arrows move over the rows that can be chosen, Enter chooses, Escape returns to Share.
    pub(super) fn share_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.share_items(cx);
        let enabled: Vec<_> = (0..items.len()).filter(|index| !items[*index].1).collect();
        let at = enabled
            .iter()
            .position(|index| Some(*index) == self.share.index);
        match event.keystroke.key.as_str() {
            "up" | "down" if !enabled.is_empty() => {
                let step = if event.keystroke.key == "down" {
                    1
                } else {
                    enabled.len() - 1
                };
                let next = at.map_or(0, |at| (at + step) % enabled.len());
                self.share.index = Some(enabled[next]);
            }
            "enter" | "space" => {
                if let Some(at) = at {
                    let label = items[enabled[at]].0;
                    self.tab_menu = None;
                    self.share.focus.focus(window, cx);
                    self.choose_share(label, window, cx);
                }
            }
            "escape" | "tab" => {
                self.tab_menu = None;
                self.share.focus.focus(window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn share_items(&self, cx: &gpui::App) -> Vec<(&'static str, bool, bool)> {
        let empty = self.clean_notes().is_empty();
        let row = |service, send, connect| {
            if Connected::has(service, cx) {
                (send, empty, false)
            } else {
                (connect, false, false)
            }
        };
        vec![
            ("Email follow-up", empty, false),
            row(Service::Slack, "Send to Slack", "Connect Slack"),
            row(Service::Zapier, "Send to Zapier", "Connect Zapier"),
        ]
    }

    pub(super) fn choose_share(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match label {
            "Email follow-up" => self.email_follow_up(cx),
            "Send to Slack" => self.preview(Service::Slack, window, cx),
            "Send to Zapier" => self.preview(Service::Zapier, window, cx),
            "Connect Slack" | "Connect Zapier" => {
                cx.emit(NoteEvent::Open(Route::settings("connections")));
            }
            _ => {}
        }
    }

    fn preview(&mut self, service: Service, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.current else {
            return;
        };
        let title = session.summary.title.trim().to_owned();
        let id = session.summary.id.clone();
        let notes = self.clean_sections();
        let runtime = self.runtime.clone();
        let asked = id.clone();
        let Ok(load) = runtime.submit(move |services| async move { load(services, asked).await })
        else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let loaded = load.receive().await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Another note was opened meanwhile.
                if this.current.as_ref().map(|open| &open.summary.id) != Some(&id) {
                    return;
                }
                let Ok((_, steps)) = loaded else {
                    toasts::error(
                        match service {
                            Service::Slack => "Couldn't send to Slack. Try again.",
                            Service::Zapier => "Couldn't send to Zapier. Try again.",
                        },
                        cx,
                    );
                    return;
                };
                let modal = cx.new(|cx| {
                    let mut preview =
                        SlackPreview::new(service, runtime, title, notes, steps, window, cx);
                    preview.note = Some(id.clone());
                    preview
                });
                let closed = cx.subscribe_in(
                    &modal,
                    window,
                    |this, _, _: &SlackPreviewEvent, window, cx| {
                        this.slack = None;
                        this.share.focus.focus(window, cx);
                        cx.notify();
                    },
                );
                this.slack = Some((modal, closed));
                cx.notify();
            });
        })
        .detach();
    }

    /// The shown summary as plain text, else the first one.
    fn clean_notes(&self) -> String {
        joined(&self.clean_sections())
    }

    fn clean_sections(&self) -> Vec<Section> {
        let tabs = self.tabs();
        let id = match current_tab(self.view.as_ref(), false, &tabs) {
            NoteTab::Summary(id) => Some(id),
            _ => tabs.iter().find_map(|tab| match tab {
                NoteTab::Summary(id) => Some(id.clone()),
                _ => None,
            }),
        };
        let title = self.current.as_ref().map(|open| open.summary.title.trim());
        id.and_then(|id| self.details.summaries.iter().find(|s| s.id.0 == id))
            .map(|s| sections(&stored_markdown(&s.body, &s.body_format)))
            .map(|found| without_title(found, title.unwrap_or_default()))
            .unwrap_or_default()
    }

    pub(super) fn email_follow_up(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.current else {
            return;
        };
        let title = session.summary.title.trim().to_owned();
        let id = session.summary.id.clone();
        let notes = self.clean_notes();
        let me = crate::product::account::current(cx)
            .user
            .and_then(|user| user.email)
            .unwrap_or_default();
        let Ok(load) = self
            .runtime
            .submit(move |services| async move { load(services, id).await })
        else {
            return;
        };
        let runtime = self.runtime.clone();
        let note = session.summary.id.clone();
        cx.spawn(async move |_, cx| {
            let Ok((emails, steps)) = load.receive().await else {
                cx.update(|cx| toasts::error("Couldn't open the email draft", cx));
                return;
            };
            cx.update(|cx| {
                let mut body = format!("{title}\n\n{notes}");
                if !steps.is_empty() {
                    let heading = crate::i18n::t("Next steps", cx);
                    body = format!("{body}\n\n{heading}\n• {}", steps.join("\n• "));
                }
                let emails: Vec<_> = emails.iter().map(String::as_str).collect();
                let paste = crate::i18n::t("Paste the notes here.", cx);
                let draft = draft(&emails, &me, &title, body.trim(), paste);
                if let Some(body) = draft.clipboard {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(body));
                    toasts::success(
                        if draft.guests_left_out {
                            "Notes copied. Too many guests for the link, so add them in the email."
                        } else {
                            "Notes copied. Paste them into the email."
                        },
                        cx,
                    );
                }
                cx.open_url(&draft.url);
            });
            let _ = getting_started::mark_shared(&runtime, &note, Shared::Ready).await;
        })
        .detach();
    }
}

/// A heading, empty before the first one, and the plain text under it.
pub(super) type Section = (String, String);

/// Plain text by heading, with a ticked task kept apart from an open one.
fn sections(markdown: &str) -> Vec<Section> {
    let mut found = vec![(String::new(), Vec::new())];
    for line in markdown.lines() {
        let heading = line.trim_start_matches('#');
        if (1..=6).contains(&(line.len() - heading.len())) && heading.starts_with(' ') {
            found.push((markdown_to_text(heading.trim()), Vec::new()));
            continue;
        }
        let item = line.trim_start();
        let item = item.strip_prefix("- ").or_else(|| item.strip_prefix("* "));
        let line = match item.and_then(|item| item.split_at_checked(4)) {
            Some(("[ ] ", task)) => format!("• {task}"),
            Some(("[x] " | "[X] ", task)) => format!("✓ {task}"),
            _ => line.to_owned(),
        };
        if let Some((_, body)) = found.last_mut() {
            body.push(line);
        }
    }
    found
        .into_iter()
        .map(|(heading, body)| (heading, markdown_to_text(&body.join("\n"))))
        .filter(|(heading, body)| !heading.is_empty() || !body.is_empty())
        .collect()
}

/// What is shared starts with the title, so notes that open with the same heading don't repeat it.
fn without_title(mut found: Vec<Section>, title: &str) -> Vec<Section> {
    if let Some((heading, body)) = found.first_mut()
        && heading.to_lowercase() == title.to_lowercase()
    {
        heading.clear();
        if body.is_empty() {
            found.remove(0);
        }
    }
    found
}

/// The sections as one text: a heading sits on its own text, a blank line between sections.
pub(super) fn joined(sections: &[Section]) -> String {
    sections
        .iter()
        .map(|(heading, body)| format!("{heading}\n{body}").trim().to_owned())
        .collect::<Vec<_>>()
        .join("\n\n")
}

async fn load(
    services: desktop_runtime::Services,
    id: SessionId,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut found = Vec::new();
    for (sql, column) in [(PEOPLE_SQL, "email"), (STEPS_SQL, "text")] {
        let rows = services
            .executor
            .execute(sql.into(), vec![json!(id.0)])
            .await
            .map_err(crate::workspace::mutations::failure)?;
        found.push(
            rows.iter()
                .filter_map(|row| row[column].as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
    }
    let steps = found.pop().unwrap_or_default();
    Ok((found.pop().unwrap_or_default(), steps))
}

/// Windows cuts longer mail links, so a longer body travels on the clipboard instead.
const LONGEST_LINK: usize = 2000;

pub(super) struct Draft {
    pub url: String,
    /// The body, when it was too long for the link: copy it before opening the draft.
    pub clipboard: Option<String>,
    /// The guests alone made the link too long, so it has no To line.
    pub guests_left_out: bool,
}

/// A draft to everyone in `emails` but `me`. `paste` is the body when `body` does not fit.
pub(super) fn draft(emails: &[&str], me: &str, subject: &str, body: &str, paste: &str) -> Draft {
    // An invite's address is not ours: one that could add a header or a field is left out.
    let plain = |email: &&str| {
        email.matches('@').count() == 1
            && !email
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "?&=#%,;<>\"".contains(c))
    };
    let to = emails
        .iter()
        .map(|email| email.trim())
        .filter(|email| plain(email) && !email.eq_ignore_ascii_case(me))
        .map(|email| encode(email).replace("%40", "@"))
        .collect::<Vec<_>>()
        .join(",");
    let link = |to: &str, body: &str| {
        format!(
            "mailto:{to}?subject={}&body={}",
            encode(subject),
            encode(body)
        )
    };
    let url = link(&to, body);
    if url.len() <= LONGEST_LINK {
        return Draft {
            url,
            clipboard: None,
            guests_left_out: false,
        };
    }
    let mut url = link(&to, paste);
    let guests_left_out = url.len() > LONGEST_LINK && !to.is_empty();
    if guests_left_out {
        url = link("", paste);
    }
    Draft {
        url,
        clipboard: Some(body.to_owned()),
        guests_left_out,
    }
}

/// Percent-encoding as mail links read it: a space is %20, never +.
fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use desktop_runtime::{Profile, RuntimeHandle};

    use super::*;

    #[gpui::test]
    fn the_draft_carries_notes_and_open_steps_but_not_my_notes(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        futures::executor::block_on(
            runtime
                .submit(|services| async move {
                    for sql in [
                        "INSERT INTO sessions(id,title) VALUES ('s','Sync')",
                        "INSERT INTO session_documents(id,session_id,kind,body_format,body) VALUES
                            ('s','s','note','markdown','private memo'),
                            ('d','s','summary','markdown','## Decisions\n- Ship it\n\n## Next steps\n- [ ] Send mocks\n- [x] Old task')",
                        "INSERT INTO humans(id,name,email) VALUES ('h','Ana','ana@example.com')",
                        "INSERT INTO session_participants(id,session_id,human_id,source) VALUES ('p','s','h','auto')",
                        "INSERT INTO action_items(id,session_id,source_type,source_id,text,status) VALUES
                            ('1','s','enhanced_note','d','Send mocks','open'),
                            ('2','s','enhanced_note','d','Old task','done'),
                            ('3','s','session_raw_note','s','Private task','open'),
                            ('4','s','manual','','Book the room','open')",
                        r#"INSERT INTO transcripts(id,session_id,words_json) VALUES
                            ('t','s','[{"text":"spokenword","start_ms":0,"end_ms":1,"channel":0}]')"#,
                    ] {
                        services
                            .executor
                            .execute(sql.into(), vec![])
                            .await
                            .map_err(crate::workspace::mutations::failure)?;
                    }
                    Ok(())
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        cx.update(crate::ui::theme::UiFonts::init);
        let (note, cx) =
            cx.add_window_view(|window, cx| NoteView::new(runtime.clone(), window, cx));
        note.update(cx, |note, cx| note.open(SessionId("s".into()), cx));
        let mut url = None;
        for _ in 0..2_000 {
            cx.run_until_parked();
            if url.is_none() && note.read_with(cx, |note, _| !note.clean_notes().is_empty()) {
                note.update(cx, |note, cx| note.email_follow_up(cx));
                url = Some(String::new());
            }
            if let Some(opened) = cx.opened_url() {
                url = Some(opened);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let url = url.expect("the notes load");
        assert!(
            url.starts_with("mailto:ana@example.com?subject=Sync&body=Sync"),
            "{url}"
        );
        for sent in [
            "Ship%20it",
            "%E2%80%A2%20Send%20mocks",
            "%E2%9C%93%20Old%20task",
            "Book%20the%20room",
        ] {
            assert!(url.contains(sent), "{sent} missing: {url}");
        }
        assert_eq!(url.matches("Send%20mocks").count(), 1, "{url}");
        // The same note to Slack and Zapier: the transcript is never sent.
        for service in [Service::Slack, Service::Zapier] {
            note.update_in(cx, |note, window, cx| {
                note.slack = None;
                note.preview(service, window, cx);
            });
            let mut message = None;
            for _ in 0..2_000 {
                cx.run_until_parked();
                message = note.read_with(cx, |note, cx| {
                    let (modal, _) = note.slack.as_ref()?;
                    Some(modal.read(cx).message(cx))
                });
                if message.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let message = message.expect("the preview opens");
            assert!(message.contains("Ship it"), "{message}");
            for kept in ["spokenword", "private", "Private"] {
                assert!(!message.contains(kept), "{kept} sent: {message}");
            }
        }
        for kept in ["private", "Private", "spokenword", "%5B"] {
            assert!(!url.contains(kept), "{kept} sent: {url}");
        }
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[gpui::test]
    fn the_share_menu_works_by_keyboard(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        futures::executor::block_on(
            runtime
                .submit(|services| async move {
                    services
                        .executor
                        .execute(
                            "INSERT INTO sessions(id,title) VALUES ('s','Sync')".into(),
                            vec![],
                        )
                        .await
                        .map_err(crate::workspace::mutations::failure)
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        cx.update(crate::ui::theme::UiFonts::init);
        let (note, cx) =
            cx.add_window_view(|window, cx| NoteView::new(runtime.clone(), window, cx));
        note.update(cx, |note, cx| note.open(SessionId("s".into()), cx));
        for _ in 0..2_000 {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            if cx.debug_bounds("note-share").is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let button = note.read_with(cx, |note, _| note.share.focus.clone());
        cx.update(|window, cx| button.focus(window, cx));
        let open = |cx: &mut gpui::VisualTestContext| {
            crate::ui::a11y::press_and_release(cx, "enter");
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert!(note.read_with(cx, |note, _| note.tab_menu.is_some()));
        };

        open(cx);
        cx.simulate_keystrokes("escape");
        assert!(note.read_with(cx, |note, _| note.tab_menu.is_none()));
        assert!(cx.update(|window, _| button.is_focused(window)));

        // With no notes yet, only the two Connect rows can be chosen.
        open(cx);
        cx.simulate_keystrokes("down up");
        assert_eq!(note.read_with(cx, |note, _| note.share.index), Some(2));
        cx.simulate_keystrokes("enter");
        assert!(note.read_with(cx, |note, _| note.tab_menu.is_none()));
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[gpui::test]
    fn share_asked_from_home_opens_at_its_button_and_is_forgotten_for_another_note(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        futures::executor::block_on(
            runtime
                .submit(|services| async move {
                    services
                        .executor
                        .execute(
                            "INSERT INTO sessions(id,title,deleted_at) VALUES ('s','Sync',NULL),\
                             ('o','Other',NULL),('gone','Gone','2026-12-01T00:00:00Z')"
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
        cx.update(crate::ui::theme::UiFonts::init);
        let (note, cx) =
            cx.add_window_view(|window, cx| NoteView::new(runtime.clone(), window, cx));
        let show = |id: &'static str, cx: &mut gpui::VisualTestContext| {
            note.update(cx, |note, cx| note.open(SessionId(id.into()), cx));
            for _ in 0..2_000 {
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                cx.run_until_parked();
                if note.read_with(cx, |note, _| {
                    note.current
                        .as_ref()
                        .is_some_and(|open| open.summary.id.0.as_ref() == id)
                        && !note.details_pending()
                }) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let menu = |cx: &mut gpui::VisualTestContext| {
            note.read_with(cx, |note, _| note.tab_menu.is_some())
        };

        note.update(cx, |note, _| {
            note.share_when_open(Some(SessionId("s".into())))
        });
        show("s", cx);
        assert!(menu(cx));
        // The menu hangs under the button as painted, not where it was before the first paint.
        note.read_with(cx, |note, _| {
            let button = note.share.at.get();
            assert_ne!(button, Default::default());
            let under = gpui::point(button.left(), button.bottom() + px(4.));
            assert_eq!(note.tab_menu.as_ref().map(|menu| menu.0), Some(under));
        });
        note.update(cx, |note, _| note.tab_menu = None);

        // Asked for one note, then another opened: the menu never turns up by itself.
        note.update(cx, |note, _| {
            note.share_when_open(Some(SessionId("s".into())))
        });
        show("o", cx);
        show("s", cx);
        assert!(!menu(cx));

        // Nor after an open that failed.
        note.update(cx, |note, _| {
            note.share_when_open(Some(SessionId("gone".into())))
        });
        note.update(cx, |note, cx| note.open(SessionId("gone".into()), cx));
        let mut forgotten = false;
        for _ in 0..2_000 {
            cx.run_until_parked();
            forgotten = note.read_with(cx, |note, _| note.share_on_open.is_none());
            if forgotten {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(forgotten);
        assert!(!menu(cx));
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[test]
    fn a_heading_sits_on_its_text() {
        let found =
            sections("Intro\n\n## **Decisions**\n\n- Ship it\n\n# Next\n\n- [x] Done\n#tag");
        assert_eq!(found[1], ("Decisions".into(), "• Ship it".into()));
        assert_eq!(
            joined(&found),
            "Intro\n\nDecisions\n• Ship it\n\nNext\n✓ Done\n#tag"
        );
    }

    #[test]
    fn a_first_heading_that_repeats_the_title_goes() {
        let shared = |notes, title| joined(&without_title(sections(notes), title));
        let notes = "# Company performance\n\n- Pro is \\$25\n\n## Next\n\n- Ship";
        assert_eq!(
            shared(notes, "Company Performance"),
            "• Pro is $25\n\nNext\n• Ship"
        );
        assert_eq!(
            shared("# Sync\n\n## Next\n\n- Ship", "Sync"),
            "Next\n• Ship"
        );
        // Only the first one, and only when it is the title.
        assert_eq!(
            shared("# Plans\n\nA\n\n# Sync\n\nB", "Sync"),
            "Plans\nA\n\nSync\nB"
        );
        assert_eq!(shared("Intro", ""), "Intro");
    }

    #[test]
    fn a_draft_addresses_the_others_and_nothing_can_add_a_field() {
        let emails = [
            "ana@example.com",
            "Me@Example.com",
            "",
            "eve@example.com?bcc=x@example.com",
            "bo+notes@example.com",
        ];
        let short = draft(&emails, "me@example.com", "Q&A", "A & B?\nनमस्ते", "Paste");
        assert_eq!(
            short.url,
            "mailto:ana@example.com,bo%2Bnotes@example.com?subject=Q%26A&body=A%20%26%20B%3F%0A%E0%A4%A8%E0%A4%AE%E0%A4%B8%E0%A5%8D%E0%A4%A4%E0%A5%87"
        );
        assert!(short.clipboard.is_none());

        let body = "word ".repeat(500);
        let crowd: Vec<_> = (0..200).map(|n| format!("guest{n}@example.com")).collect();
        let crowd: Vec<_> = crowd.iter().map(String::as_str).collect();
        let crowded = draft(&crowd, "", "Notes", "Short", "Paste");
        assert!(crowded.guests_left_out && crowded.url.starts_with("mailto:?"));
        assert!(crowded.url.len() <= LONGEST_LINK);
        assert_eq!(crowded.clipboard.as_deref(), Some("Short"));
        let long = draft(&[], "", "Notes", &body, "Paste");
        assert_eq!(long.url, "mailto:?subject=Notes&body=Paste");
        assert_eq!(long.clipboard.as_deref(), Some(body.as_str()));
    }
}
