//! Action items inbox: follow-ups mirrored from notes and summaries into `action_items`,
//! grouped across meetings with edit, status, assignee and a path back to the source note.

use std::collections::{HashMap, HashSet};

use desktop_runtime::{CancellationToken, RuntimeHandle, ServiceError, SessionId};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, Entity, EventEmitter, FocusHandle, IntoElement,
    KeyDownEvent, Render, SharedString, Styled, Subscription, Window, div, ease_out_quint,
    prelude::*, px, svg,
};
use serde_json::{Value, json};

use crate::application::lock::{self, AppLock, NoteAccess};
use crate::editor::tasks::InboxEdit;
use crate::meeting::model::failure;
use crate::product::controls;
use crate::ui::a11y::Accessible;
use crate::ui::input::{InputEvent, TextInput};
use crate::ui::theme::{Theme, radius, theme};
use crate::workspace::reminders::{self, SendError};

pub enum ActionItemsEvent {
    OpenSession(SessionId),
}

impl EventEmitter<ActionItemsEvent> for ActionItemsView {}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    id: String,
    session_id: String,
    title: String,
    text: String,
    status: String,
    assignee_human_id: String,
    assignee_name: String,
    meeting_title: String,
}

impl Item {
    fn from_row(row: &Value) -> Option<Self> {
        let text = |key: &str| row[key].as_str().unwrap_or_default().trim().to_owned();
        let id = text("id");
        if id.is_empty() {
            return None;
        }
        let title = text("meeting_title");
        Some(Self {
            id,
            session_id: text("resolved_session"),
            title: text("title"),
            text: text("text"),
            status: text("status"),
            assignee_human_id: text("assignee_human_id"),
            assignee_name: text("assignee_name"),
            meeting_title: title,
        })
    }

    fn accessible(&self, cx: &gpui::App) -> bool {
        lock::note_access(&SessionId(self.session_id.as_str().into()), cx) == NoteAccess::Open
    }

    fn done(&self) -> bool {
        matches!(self.status.as_str(), "done" | "completed")
    }
}

#[derive(Clone, Debug, PartialEq)]
struct AssigneeOption {
    id: String,
    name: String,
}

#[derive(Clone)]
struct RowFocus {
    toggle: FocusHandle,
    open: FocusHandle,
}

impl RowFocus {
    fn new(cx: &mut Context<ActionItemsView>) -> Self {
        Self {
            toggle: cx.focus_handle().tab_stop(true),
            open: cx.focus_handle().tab_stop(true),
        }
    }
}

struct DetailFocus {
    save: FocusHandle,
    toggle: FocusHandle,
    open: FocusHandle,
    reminders: FocusHandle,
}

impl DetailFocus {
    fn new(cx: &mut Context<ActionItemsView>) -> Self {
        Self {
            save: cx.focus_handle().tab_stop(true),
            toggle: cx.focus_handle().tab_stop(true),
            open: cx.focus_handle().tab_stop(true),
            reminders: cx.focus_handle().tab_stop(true),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Open,
    Done,
    All,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Done => "Done",
            Self::All => "All",
        }
    }

    fn accepts(self, item: &Item) -> bool {
        match self {
            Self::Open => !item.done(),
            Self::Done => item.done(),
            Self::All => true,
        }
    }

    fn empty_state(self, has_items: bool) -> (&'static str, &'static str) {
        if !has_items {
            return (
                "No action items yet",
                "Follow-ups from your meetings and notes will appear here.",
            );
        }
        match self {
            Self::Open => (
                "No open action items",
                "Everything here is checked off. Switch to Done or All to review completed items.",
            ),
            Self::Done => (
                "No completed items yet",
                "Check off a follow-up and it will move here. Switch to Open to see what's still in progress.",
            ),
            Self::All => (
                "No action items yet",
                "Follow-ups from your meetings and notes will appear here.",
            ),
        }
    }
}

const HEADER_SUBTITLE: &str = "Follow-ups from all your meetings.";

pub(crate) const ITEMS_SQL: &str = "SELECT a.id, a.session_id, a.source_type, a.source_id, a.text, a.status, a.assignee_human_id, COALESCE(h.name, '') AS assignee_name, a.due_at, a.updated_at, COALESCE(s.title, '') AS meeting_title, COALESCE(s.title, '') AS title, COALESCE(s.started_at, s.created_at, '') AS meeting_at, s.id AS resolved_session FROM action_items a LEFT JOIN session_documents sd ON a.source_type = 'enhanced_note' AND sd.id = a.source_id AND sd.deleted_at IS NULL JOIN sessions s ON s.id = COALESCE(CASE WHEN a.source_type = 'session_raw_note' THEN a.source_id END, CASE WHEN a.source_type = 'enhanced_note' THEN sd.session_id END, NULLIF(a.session_id, ''), NULLIF(a.source_id, '')) AND s.deleted_at IS NULL LEFT JOIN humans h ON h.id = a.assignee_human_id AND h.deleted_at IS NULL WHERE a.deleted_at IS NULL AND (s.locked = 0 OR s.id IN (SELECT value FROM json_each(?1))) ORDER BY CASE WHEN a.status IN ('done', 'completed') THEN 1 ELSE 0 END, a.updated_at DESC, a.id LIMIT 500";

const REMINDERS_SQL: &str = "SELECT value_json FROM app_settings WHERE id = ?1";

const ASSIGNEES_SQL: &str = "SELECT DISTINCT h.id AS id, h.name AS name FROM humans h JOIN session_participants p ON p.human_id = h.id AND p.session_id = ?1 AND p.deleted_at IS NULL AND p.source <> 'excluded' WHERE h.deleted_at IS NULL AND TRIM(h.name) <> '' ORDER BY h.name COLLATE NOCASE LIMIT 50";

fn lookup_matches_selected_session(selected: Option<&str>, requested: &str) -> bool {
    selected == Some(requested)
}

pub struct ActionItemsView {
    runtime: RuntimeHandle,
    items: Vec<Item>,
    filter: Filter,
    selected: Option<String>,
    draft: Entity<TextInput>,
    draft_for: Option<String>,
    assignees: Vec<AssigneeOption>,
    assignees_for: Option<String>,
    loading: bool,
    saving: bool,
    /// The Reminders switch in Settings, read with the items.
    reminders_on: bool,
    sending: bool,
    // Id and text sent. shortcut: forgotten on restart; store it with the item if needed.
    sent: HashSet<(String, String)>,
    error: String,
    load_error: String,
    progress_from: f32,
    progress_generation: u64,
    pending_completion: Option<String>,
    completion_id: Option<String>,
    completion_generation: u64,
    cancel: CancellationToken,
    focus: FocusHandle,
    focus_pending: bool,
    retry_focus: FocusHandle,
    filter_focus: [FocusHandle; 3],
    row_focus: HashMap<String, RowFocus>,
    assignee_focus: HashMap<(String, String), FocusHandle>,
    detail_focus: DetailFocus,
    _subscription: Subscription,
    lock_subscription: Option<Subscription>,
}

impl ActionItemsView {
    pub fn new(runtime: RuntimeHandle, cx: &mut Context<Self>) -> Self {
        let filter_focus = [
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
        ];
        let detail_focus = DetailFocus::new(cx);
        let draft =
            cx.new(|cx| TextInput::new(crate::i18n::t("Edit action item", cx), cx).inline());
        let subscription = cx.subscribe(&draft, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Submitted => this.save_text(cx),
            _ => cx.notify(),
        });
        Self {
            runtime,
            items: Vec::new(),
            filter: Filter::Open,
            selected: None,
            draft,
            draft_for: None,
            assignees: Vec::new(),
            assignees_for: None,
            loading: false,
            saving: false,
            reminders_on: false,
            sending: false,
            sent: HashSet::new(),
            error: String::new(),
            load_error: String::new(),
            progress_from: 0.,
            progress_generation: 0,
            pending_completion: None,
            completion_id: None,
            completion_generation: 0,
            cancel: CancellationToken::new(),
            focus: cx.focus_handle(),
            focus_pending: false,
            retry_focus: cx.focus_handle().tab_stop(true),
            filter_focus,
            row_focus: HashMap::new(),
            assignee_focus: HashMap::new(),
            detail_focus,
            _subscription: subscription,
            lock_subscription: None,
        }
    }

    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.lock_subscription = Some(cx.observe_global::<AppLock>(Self::reload_for_access));
        self.focus_pending = true;
        self.pending_completion = None;
        self.completion_id = None;
        self.completion_generation = 0;
        self.progress_from = 0.;
        self.progress_generation = 0;
        self.reload_for_access(cx);
    }

    fn reload_for_access(&mut self, cx: &mut Context<Self>) {
        // A read started before the lock can still return rows from a revealed note.
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        self.items.retain(|item| item.accessible(cx));
        self.sync_selection(cx);
        self.load(cx);
        cx.notify();
    }

    pub fn suspend(&mut self) {
        self.lock_subscription = None;
        self.cancel.cancel();
        self.pending_completion = None;
        self.loading = false;
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let cancel = self.cancel.clone();
        self.loading = true;
        self.error.clear();
        self.load_error.clear();
        let reply = self.runtime.read(cancel.clone(), |services| async move {
            let rows = services
                .executor
                .execute(ITEMS_SQL.into(), vec![crate::meeting::access::param()])
                .await
                .map_err(failure)?;
            let reminders_on = services
                .executor
                .execute(REMINDERS_SQL.into(), vec![reminders::SETTING.into()])
                .await
                .is_ok_and(|setting| {
                    setting
                        .first()
                        .is_some_and(|row| row["value_json"] == "true")
                });
            let items = rows
                .iter()
                .filter_map(Item::from_row)
                .collect::<Vec<Item>>();
            Ok((items, reminders_on))
        });
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                if cancel.is_cancelled() {
                    return;
                }
                this.loading = false;
                match result {
                    Ok((mut items, reminders_on)) => {
                        this.reminders_on = reminders_on;
                        // Capture can keep a note open to meeting work after the UI relocks.
                        items.retain(|item| item.accessible(cx));
                        this.load_error.clear();
                        let previous_total = this.items.len();
                        let previous_done = this.items.iter().filter(|item| item.done()).count();
                        let previous_progress = if previous_total == 0 {
                            0.
                        } else {
                            previous_done as f32 / previous_total as f32
                        };
                        let total = items.len();
                        let done = items.iter().filter(|item| item.done()).count();
                        let progress = if total == 0 {
                            0.
                        } else {
                            done as f32 / total as f32
                        };
                        if previous_total > 0 && (progress - previous_progress).abs() > f32::EPSILON
                        {
                            this.progress_from = previous_progress;
                            this.progress_generation = this.progress_generation.wrapping_add(1);
                        } else {
                            this.progress_from = progress;
                        }
                        if let Some(id) = this.pending_completion.take()
                            && items.iter().any(|item| item.id == id && item.done())
                        {
                            this.completion_id = Some(id);
                            this.completion_generation = this.completion_generation.wrapping_add(1);
                        }
                        this.items = items;
                        let ids: Vec<String> =
                            this.items.iter().map(|item| item.id.clone()).collect();
                        for id in ids {
                            this.row_focus
                                .entry(id)
                                .or_insert_with(|| RowFocus::new(cx));
                        }
                        this.sync_selection(cx);
                    }
                    Err(error) => {
                        this.load_error = error.to_string();
                        this.pending_completion = None;
                        this.selected = None;
                        this.draft_for = None;
                        this.assignees.clear();
                        this.assignees_for = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn visible_items(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|item| self.filter.accepts(item))
    }

    #[cfg(test)]
    pub(crate) fn loaded_item_ids(&self) -> Option<Vec<&str>> {
        (!self.loading && self.load_error.is_empty())
            .then(|| self.visible_items().map(|item| item.id.as_str()).collect())
    }

    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selected) = self.selected.clone() else {
            return;
        };
        match self.items.iter().find(|item| item.id == selected).cloned() {
            Some(item) => {
                if self.draft_for.as_deref() != Some(item.id.as_str()) {
                    self.draft_for = Some(item.id.clone());
                    self.draft
                        .update(cx, |input, cx| input.set_text(item.text.clone(), cx));
                    self.load_assignees(item.session_id.clone(), cx);
                }
            }
            None => {
                self.selected = None;
                self.draft_for = None;
                self.draft
                    .update(cx, |input, cx| input.set_text(String::new(), cx));
                self.assignees.clear();
                self.assignees_for = None;
            }
        }
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(item) = self.items.iter().find(|item| item.id == id).cloned() else {
            return;
        };
        self.selected = Some(id.clone());
        self.draft_for = Some(id.clone());
        self.draft
            .update(cx, |input, cx| input.set_text(item.text.clone(), cx));
        self.ensure_assignee_handles(&id, cx);
        self.load_assignees(item.session_id, cx);
        cx.notify();
    }

    fn ensure_assignee_handles(&mut self, item_id: &str, cx: &mut Context<Self>) {
        let mut ids = vec![String::new()];
        ids.extend(self.assignees.iter().map(|option| option.id.clone()));
        for option_id in ids {
            self.assignee_focus
                .entry((item_id.to_owned(), option_id))
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
        }
    }

    fn load_assignees(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.assignees_for.as_deref() == Some(session_id.as_str()) {
            return;
        }
        self.assignees_for = Some(session_id.clone());
        self.assignees.clear();
        let requested_session = session_id.clone();
        let reply = self
            .runtime
            .read(CancellationToken::new(), move |services| async move {
                let rows = services
                    .executor
                    .execute(ASSIGNEES_SQL.into(), vec![json!(session_id)])
                    .await
                    .map_err(failure)?;
                Ok(rows
                    .iter()
                    .filter_map(|row| {
                        let id = row["id"].as_str()?.trim();
                        let name = row["name"].as_str()?.trim();
                        (!id.is_empty() && !name.is_empty()).then(|| AssigneeOption {
                            id: id.to_owned(),
                            name: name.to_owned(),
                        })
                    })
                    .collect::<Vec<AssigneeOption>>())
            });
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                let current_session = this
                    .selected
                    .as_ref()
                    .and_then(|id| this.items.iter().find(|item| &item.id == id))
                    .map(|item| item.session_id.as_str());
                if !lookup_matches_selected_session(current_session, &requested_session) {
                    return;
                }
                if let Ok(mut options) = result {
                    if let Some(item) = this
                        .selected
                        .as_ref()
                        .and_then(|id| this.items.iter().find(|item| &item.id == id))
                        && !item.assignee_human_id.is_empty()
                        && !options
                            .iter()
                            .any(|option| option.id == item.assignee_human_id)
                    {
                        options.push(AssigneeOption {
                            id: item.assignee_human_id.clone(),
                            name: if item.assignee_name.is_empty() {
                                "Assigned".to_owned()
                            } else {
                                item.assignee_name.clone()
                            },
                        });
                    }
                    this.assignees = options;
                    if let Some(selected) = this.selected.clone() {
                        this.ensure_assignee_handles(&selected, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_edit(&mut self, id: String, edit: InboxEdit, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        self.error.clear();
        cx.notify();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::editor::tasks::apply_inbox_edit(&runtime, id, edit).await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(()) => this.load(cx),
                    Err(error) => {
                        this.pending_completion = None;
                        this.error = if matches!(error, ServiceError::Conflict) {
                            "This follow-up changed in its source note or the note is locked. Reopen the note to see the latest version."
                                .into()
                        } else {
                            "Couldn't save this change. Try again.".into()
                        };
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn save_text(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let text = self.draft.read(cx).buffer.text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let Some(item) = self.items.iter().find(|item| item.id == id) else {
            return;
        };
        if item.text == text {
            return;
        }
        self.apply_edit(id, InboxEdit::Text(text), cx);
    }

    fn toggle_done(&mut self, id: String, done: bool, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.pending_completion = done.then(|| id.clone());
        if !done {
            self.completion_id = None;
        }
        self.apply_edit(id, InboxEdit::Done(done), cx);
    }

    fn assign(&mut self, id: String, assignee: String, cx: &mut Context<Self>) {
        self.apply_edit(id, InboxEdit::Assignee(assignee), cx);
    }

    fn send_to_reminders(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(item) = self.items.iter().find(|item| item.id == id) else {
            return;
        };
        if self.sending {
            return;
        }
        self.sending = true;
        self.error.clear();
        let reminders = reminders::reminders(cx);
        let (title, notes) = (item.text.clone(), item.meeting_title.clone());
        let sent_title = title.clone();
        // The first send waits on the system's access prompt.
        let sent = cx
            .background_executor()
            .spawn(async move { reminders.send(&title, &notes) });
        cx.spawn(async move |this, cx| {
            let result = sent.await;
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                match result {
                    Ok(()) => {
                        this.sent.insert((id, sent_title));
                    }
                    Err(error) => {
                        let message = match error {
                            SendError::Denied => {
                                "Allow Takeaway to use Reminders in System Settings, under Privacy & Security."
                            }
                            SendError::NoList => {
                                "Reminders has no default list. Add a list in Reminders and try again."
                            }
                            SendError::Failed => "Could not send to Reminders. Try again.",
                        };
                        this.error = crate::i18n::t(message, cx).into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn source_actions(
        &self,
        item: &Item,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let open = crate::i18n::t_resolved("Open meeting", cx);
        let session_id = item.session_id.clone();
        let sent = self.sent.contains(&(item.id.clone(), item.text.clone()));
        // An unsaved edit is saved first, so Reminders never holds text the item does not.
        let saved = self.draft.read(cx).buffer.text.trim() == item.text;
        let can_send = !sent && !self.sending && saved && !item.text.is_empty();
        let send = crate::i18n::t(
            if sent {
                "Sent to Reminders"
            } else {
                "Send to Reminders"
            },
            cx,
        );
        let id = item.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Self::action_button(
                    SharedString::from("action-item-open-meeting"),
                    open.text,
                    false,
                    !session_id.is_empty(),
                    &self.detail_focus.open,
                    window,
                    colors,
                )
                .when(!session_id.is_empty(), |button| {
                    button.a11y_keyboard_activate(&self.detail_focus.open, cx, move |_, _, cx| {
                        if !session_id.is_empty() {
                            cx.emit(ActionItemsEvent::OpenSession(SessionId(
                                session_id.clone().into(),
                            )));
                        }
                    })
                }),
            )
            .when(self.reminders_on, |row| {
                row.child(
                    Self::action_button(
                        SharedString::from("action-item-send-to-reminders"),
                        send,
                        false,
                        can_send,
                        &self.detail_focus.reminders,
                        window,
                        colors,
                    )
                    .when(can_send, |button| {
                        button.a11y_keyboard_activate(
                            &self.detail_focus.reminders,
                            cx,
                            move |this, _, cx| this.send_to_reminders(id.clone(), cx),
                        )
                    }),
                )
            })
    }

    /// Return and Space on an assignee pill, with the Tab key's fill.
    fn assignee_press(
        pill: gpui::Stateful<gpui::Div>,
        focus: &FocusHandle,
        id: String,
        value: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let fill_id = SharedString::from(format!("action-item-assignee-{id}-{value}"));
        pill.a11y_keyboard_activate(focus, cx, move |this, _, cx| {
            if !this.saving {
                this.assign(id.clone(), value.clone(), cx);
            }
        })
        .keyboard_filled(fill_id, focus, false, window)
    }

    fn retry_button(
        &self,
        retry: crate::i18n::LocalizedText,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id("action-items-retry")
            .a11y_button(retry.text)
            .a11y_language(retry.locale)
            .h(px(34.))
            .px_4()
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(colors.primary.opacity(0.))
            .bg(colors.primary)
            .text_xs()
            .line_height(px(16.))
            .font_weight(crate::ui::theme::MEDIUM)
            .text_color(colors.primary_foreground)
            .cursor_pointer()
            .hover(|style| style.bg(colors.primary_hover))
            .a11y_keyboard_activate(&self.retry_focus, cx, |this, window, cx| {
                this.load(cx);
                this.focus.focus(window, cx);
            })
            .keyboard_filled("action-items-retry", &self.retry_focus, true, window)
            .child(retry.text)
    }

    fn action_button(
        id: SharedString,
        label: impl Into<SharedString>,
        primary: bool,
        enabled: bool,
        focus: &FocusHandle,
        window: &Window,
        colors: &Theme,
    ) -> gpui::Stateful<gpui::Div> {
        let label = label.into();
        div()
            .id(id.clone())
            .a11y_button(label.clone())
            .a11y_disabled(!enabled)
            .h(px(28.))
            .px_3()
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(if primary {
                colors.primary.opacity(0.)
            } else {
                colors.border
            })
            .text_xs()
            .line_height(px(16.))
            .font_weight(crate::ui::theme::MEDIUM)
            .when(enabled, |button| button.cursor_pointer())
            .when(!enabled, |button| button.opacity(0.55))
            .when(primary, |button| {
                button
                    .bg(colors.primary)
                    .text_color(colors.primary_foreground)
                    .when(enabled, |button| {
                        button.hover(|style| style.bg(colors.primary_hover))
                    })
            })
            .when(!primary, |button| {
                button
                    .bg(colors.background)
                    .text_color(colors.foreground)
                    .when(enabled, |button| {
                        button.hover(|style| style.bg(colors.accent))
                    })
            })
            .keyboard_filled(id, focus, primary, window)
            .child(label)
    }

    fn completion_motion<E: IntoElement + Styled + 'static>(
        id: &'static str,
        element: E,
        animating: bool,
        generation: u64,
    ) -> AnyElement {
        if !animating || crate::ui::motion::reduced() {
            return element.into_any_element();
        }
        element
            .with_animation(
                (id, generation),
                Animation::new(crate::ui::motion::BASE).with_easing(ease_out_quint()),
                |element, progress| {
                    element
                        .opacity(progress)
                        .relative()
                        .top(px(1.5 * (1. - progress)))
                },
            )
            .into_any_element()
    }

    fn progress_strip(
        &self,
        colors: &Theme,
        done_count: usize,
        open_count: usize,
        cx: &gpui::App,
    ) -> impl IntoElement {
        let total = self.items.len();
        let progress = if total == 0 {
            0.
        } else {
            done_count as f32 / total as f32
        };
        let remaining_label = if open_count == 0 {
            crate::i18n::t_resolved("All caught up", cx).text.to_owned()
        } else {
            format!("{open_count} remaining")
        };
        let summary = format!("{done_count} of {total} completed");
        let animate = self.progress_generation > 0
            && (self.progress_from - progress).abs() > f32::EPSILON
            && !crate::ui::motion::reduced();
        let fill = div()
            .h_full()
            .w(gpui::relative(progress))
            .rounded(radius::ROUND)
            .bg(colors.primary);
        let fill = if animate {
            let from = self.progress_from;
            fill.with_animation(
                ("action-items-progress", self.progress_generation),
                Animation::new(crate::ui::motion::BASE).with_easing(ease_out_quint()),
                move |fill, delta| fill.w(gpui::relative(from + (progress - from) * delta)),
            )
            .into_any_element()
        } else {
            fill.into_any_element()
        };
        div()
            .pt_3()
            .border_t_1()
            .border_color(colors.border.opacity(0.55))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .id("action-items-remaining")
                            .text_xs()
                            .line_height(px(16.))
                            .font_weight(crate::ui::theme::MEDIUM)
                            .text_color(if open_count == 0 {
                                colors.success
                            } else {
                                colors.muted_foreground
                            })
                            .child(SharedString::from(remaining_label.clone())),
                    )
                    .child(
                        div()
                            .id("action-items-progress-summary")
                            .a11y_status(format!("{summary}. {remaining_label}"), false)
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(SharedString::from(summary)),
                    ),
            )
            .child(
                div()
                    .id("action-items-progress-track")
                    .w_full()
                    .h(px(4.))
                    .rounded(radius::ROUND)
                    .bg(colors.muted)
                    .overflow_hidden()
                    .child(fill),
            )
    }

    fn header(&self, colors: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = controls::page_title(crate::i18n::t("Action items", cx));
        let subtitle = crate::i18n::t_resolved(HEADER_SUBTITLE, cx);
        let done_count = self.items.iter().filter(|item| item.done()).count();
        let open_count = self.items.len().saturating_sub(done_count);
        let count_for = |filter: Filter| match filter {
            Filter::Open => open_count,
            Filter::Done => done_count,
            Filter::All => self.items.len(),
        };
        // With no items at all the counts would all read 0, so the filters stay out of sight.
        let show_filters = self.load_error.is_empty() && !self.items.is_empty();
        let filter_button = |filter: Filter, index: usize, cx: &mut Context<Self>| {
            let label = crate::i18n::t_resolved(filter.label(), cx);
            let selected = self.filter == filter;
            let count = count_for(filter);
            let filled = crate::ui::a11y::keyboard_fill_shows(&self.filter_focus[index], window);
            let words = if selected {
                colors.foreground
            } else {
                crate::ui::a11y::words_on_fill(colors.muted_foreground, filled, colors)
            };
            let element_id = SharedString::from(format!(
                "action-items-filter-{}",
                filter.label().to_lowercase()
            ));
            div()
                .id(element_id.clone())
                .a11y_pressed(label.text, selected)
                .a11y_language(label.locale)
                .h(px(28.))
                .px_3()
                .rounded(radius::CONTROL)
                .border_1()
                .border_color(colors.background.opacity(0.))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_xs()
                .line_height(px(16.))
                .font_weight(crate::ui::theme::MEDIUM)
                .when(selected, |button| {
                    button.bg(colors.accent).text_color(colors.foreground)
                })
                .when(!selected, |button| {
                    button
                        .text_color(words)
                        .hover(|style| style.bg(colors.accent))
                })
                .a11y_keyboard_activate(&self.filter_focus[index], cx, move |this, _, cx| {
                    this.filter = filter;
                    this.completion_id = None;
                    cx.notify();
                })
                .keyboard_filled(element_id, &self.filter_focus[index], false, window)
                .child(label.text)
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .font_weight(crate::ui::theme::MEDIUM)
                        .font_features(crate::ui::theme::tabular_figures())
                        .text_color(words)
                        .child(SharedString::from(count.to_string())),
                )
        };
        div()
            .id("action-items-header")
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().min_w_0().child(title))
                    .when(show_filters, |row| {
                        row.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .flex_none()
                                .child(filter_button(Filter::Open, 0, cx))
                                .child(filter_button(Filter::Done, 1, cx))
                                .child(filter_button(Filter::All, 2, cx)),
                        )
                    }),
            )
            .child(
                div()
                    .id("action-items-subtitle")
                    .a11y_text(subtitle.text)
                    .a11y_language(subtitle.locale)
                    .max_w(px(680.))
                    .text_sm()
                    .line_height(px(20.))
                    .text_color(colors.muted_foreground)
                    .child(subtitle.text),
            )
            .when(
                !self.items.is_empty() && self.load_error.is_empty(),
                |column| column.child(self.progress_strip(colors, done_count, open_count, cx)),
            )
    }

    fn row(
        &self,
        item: &Item,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.selected.as_deref() == Some(item.id.as_str());
        let done = item.done();
        let focus = self.row_focus.get(&item.id).cloned();
        let filled = focus
            .as_ref()
            .is_some_and(|focus| crate::ui::a11y::keyboard_fill_shows(&focus.open, window));
        let grey = crate::ui::a11y::words_on_fill(colors.muted_foreground, filled, colors);
        let green = crate::ui::a11y::words_on_fill(colors.success, filled, colors);
        let label = crate::i18n::t_resolved(
            if done {
                "Mark as not done"
            } else {
                "Mark as done"
            },
            cx,
        );
        let meeting = if item.meeting_title.trim().is_empty() {
            crate::i18n::t("Untitled note", cx).to_owned()
        } else {
            item.meeting_title.clone()
        };
        let assignee = if item.assignee_name.trim().is_empty() {
            crate::i18n::t("Unassigned", cx).to_owned()
        } else {
            item.assignee_name.clone()
        };
        let meta = format!("{meeting} · {assignee}");
        let done_label = crate::i18n::t_resolved("Done", cx);
        let just_completed = done && self.completion_id.as_deref() == Some(item.id.as_str());
        let id = item.id.clone();
        let done_id = id.clone();
        let toggle_id = id.clone();
        let toggle_focus = focus.clone();
        let open_focus = focus;
        div()
            .id(SharedString::from(format!("action-item-row-{id}")))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(radius::LG)
            .border_1()
            .border_color(if selected {
                colors.primary.opacity(0.45)
            } else {
                colors.border.opacity(0.65)
            })
            .bg(if selected {
                colors.card
            } else {
                colors.background
            })
            .child(
                div()
                    .id(SharedString::from(format!("action-item-toggle-{id}")))
                    .a11y_pressed(label.text, done)
                    .a11y_disabled_language(self.saving, label.locale)
                    .size(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .when_some(toggle_focus, |box_, focus| {
                        let fill_id = SharedString::from(format!("action-item-toggle-{toggle_id}"));
                        box_.a11y_keyboard_activate(&focus.toggle, cx, move |this, _, cx| {
                            if !this.saving {
                                this.toggle_done(toggle_id.clone(), !done, cx);
                            }
                        })
                        .keyboard_filled(
                            fill_id,
                            &focus.toggle,
                            false,
                            window,
                        )
                    })
                    .child(
                        div()
                            .size(px(18.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(if done {
                                colors.primary.opacity(0.)
                            } else {
                                colors.input
                            })
                            .when(done, |box_| box_.bg(colors.primary))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(done, |box_| {
                                box_.child(Self::completion_motion(
                                    "action-item-check",
                                    svg()
                                        .path("product/CheckIcon.svg")
                                        .size(px(11.))
                                        .text_color(colors.primary_foreground),
                                    just_completed,
                                    self.completion_generation,
                                ))
                            }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("action-item-open-{id}")))
                    .a11y_pressed(item.text.clone(), selected)
                    .aria_description(meta.clone())
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .cursor_pointer()
                    .rounded(radius::CONTROL)
                    .when_some(open_focus, |view, focus| {
                        let fill_id = SharedString::from(format!("action-item-open-{id}"));
                        view.a11y_keyboard_activate(&focus.open, cx, move |this, _, cx| {
                            this.select(id.clone(), cx)
                        })
                        .keyboard_filled(
                            fill_id,
                            &focus.open,
                            false,
                            window,
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .w_full()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .line_height(px(20.))
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .text_color(if done { grey } else { colors.foreground })
                                    .when(done, |text| text.line_through())
                                    .child(if item.text.trim().is_empty() {
                                        SharedString::from(crate::i18n::t(
                                            "Untitled action item",
                                            cx,
                                        ))
                                    } else {
                                        SharedString::from(item.text.clone())
                                    }),
                            )
                            .when(done, |line| {
                                line.child(Self::completion_motion(
                                    "action-item-done-label",
                                    div()
                                        .id(SharedString::from(format!(
                                            "action-item-done-{done_id}"
                                        )))
                                        .flex_none()
                                        .text_size(px(11.))
                                        .line_height(px(16.))
                                        .font_weight(crate::ui::theme::MEDIUM)
                                        .text_color(green)
                                        .a11y_language(done_label.locale)
                                        .child(done_label.text),
                                    just_completed,
                                    self.completion_generation,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(grey)
                            .child(SharedString::from(meta)),
                    ),
            )
            .into_any_element()
    }

    fn detail(
        &self,
        item: &Item,
        colors: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let done = item.done();
        let save = crate::i18n::t_resolved("Save", cx);
        let toggle = crate::i18n::t_resolved(if done { "Mark as open" } else { "Mark done" }, cx);
        let assignee_heading = crate::i18n::t_resolved("Assignee", cx);
        let source_heading = crate::i18n::t_resolved("Source", cx);
        let unassigned = crate::i18n::t_resolved("Unassigned", cx);
        let status_label = crate::i18n::t_resolved(if done { "Done" } else { "Open" }, cx);
        let meeting = if item.meeting_title.trim().is_empty() {
            crate::i18n::t("Untitled note", cx).to_owned()
        } else {
            item.meeting_title.clone()
        };
        let id = item.id.clone();
        let selected_assignee = item.assignee_human_id.clone();
        let assignee_row = |option: AssigneeOption, cx: &mut Context<Self>| {
            let selected = selected_assignee == option.id;
            let id = item.id.clone();
            let value = option.id.clone();
            let focus = self
                .assignee_focus
                .get(&(item.id.clone(), option.id.clone()))
                .cloned();
            div()
                .id(SharedString::from(format!(
                    "action-item-assignee-{}-{}",
                    item.id, option.id
                )))
                .a11y_pressed(option.name.clone(), selected)
                .a11y_disabled(self.saving)
                .px_2()
                .py_1()
                .rounded(radius::CONTROL)
                .border_1()
                .border_color(if selected {
                    colors.primary
                } else {
                    colors.border
                })
                .when(selected, |pill| pill.bg(colors.primary.opacity(0.12)))
                .text_xs()
                .line_height(px(16.))
                .cursor_pointer()
                .hover(|style| style.bg(colors.accent))
                .when_some(focus, |pill, focus| {
                    Self::assignee_press(pill, &focus, id, value, window, cx)
                })
                .child(SharedString::from(option.name))
        };
        div()
            .w(px(300.))
            .flex_none()
            .rounded(radius::LG)
            .border_1()
            .border_color(colors.border)
            .bg(colors.card)
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .line_height(px(20.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(crate::i18n::t("Edit follow-up", cx)),
                    )
                    .child(
                        div()
                            .id("action-item-status")
                            .px_2()
                            .py(px(2.))
                            .rounded(radius::ROUND)
                            .when(done, |pill| {
                                pill.bg(colors.primary.opacity(0.14))
                                    .text_color(colors.primary)
                            })
                            .when(!done, |pill| {
                                pill.bg(colors.accent).text_color(colors.muted_foreground)
                            })
                            .text_xs()
                            .line_height(px(16.))
                            .font_weight(crate::ui::theme::MEDIUM)
                            .a11y_language(status_label.locale)
                            .child(status_label.text),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_h(px(64.))
                    .px_3()
                    .py_2()
                    .rounded(radius::CONTROL)
                    .border_1()
                    .border_color(colors.input)
                    .text_sm()
                    .child(self.draft.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Self::action_button(
                            SharedString::from("action-item-save"),
                            save.text,
                            true,
                            !self.saving,
                            &self.detail_focus.save,
                            window,
                            colors,
                        )
                        .when(!self.saving, |button| {
                            button.a11y_keyboard_activate(
                                &self.detail_focus.save,
                                cx,
                                |this, _, cx| {
                                    if !this.saving {
                                        this.save_text(cx);
                                    }
                                },
                            )
                        }),
                    )
                    .child(
                        Self::action_button(
                            SharedString::from("action-item-toggle-status"),
                            toggle.text,
                            false,
                            !self.saving,
                            &self.detail_focus.toggle,
                            window,
                            colors,
                        )
                        .when(!self.saving, |button| {
                            button.a11y_keyboard_activate(
                                &self.detail_focus.toggle,
                                cx,
                                move |this, _, cx| {
                                    if !this.saving {
                                        this.toggle_done(id.clone(), !done, cx);
                                    }
                                },
                            )
                        }),
                    ),
            )
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(16.))
                            .font_weight(crate::ui::theme::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child(assignee_heading.text),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(assignee_row(
                                AssigneeOption {
                                    id: String::new(),
                                    name: unassigned.text.to_string(),
                                },
                                cx,
                            ))
                            .children(
                                self.assignees
                                    .iter()
                                    .cloned()
                                    .map(|option| assignee_row(option, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(16.))
                            .font_weight(crate::ui::theme::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child(source_heading.text),
                    )
                    .child(
                        div()
                            .text_sm()
                            .line_height(px(20.))
                            .child(SharedString::from(meeting)),
                    )
                    .child(self.source_actions(item, colors, window, cx)),
            )
            .into_any_element()
    }
}

impl Render for ActionItemsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        if self.focus_pending
            || window
                .focused(cx)
                .is_none_or(|focused| !focused.is_rendered(window))
        {
            if !self.focus.is_focused(window) {
                self.focus.focus(window, cx);
            }
            self.focus_pending = false;
        }
        let visible: Vec<Item> = self.visible_items().cloned().collect();
        let selected = self
            .selected
            .as_ref()
            .and_then(|id| self.items.iter().find(|item| &item.id == id))
            .cloned();
        let list = if self.loading && self.items.is_empty() && self.load_error.is_empty() {
            let loading = crate::i18n::t_resolved("Loading action items…", cx);
            div()
                .id("action-items-loading")
                .a11y_status(loading.text, false)
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .flex_col()
                .gap_3()
                .text_center()
                .child(crate::meeting::widgets::spinner(
                    "action-items-loading-spinner",
                    20.,
                    colors.primary,
                ))
                .child(
                    div()
                        .text_sm()
                        .line_height(px(20.))
                        .text_color(colors.muted_foreground)
                        .child(loading.text),
                )
                .into_any_element()
        } else if !self.load_error.is_empty() {
            let title = crate::i18n::t_resolved("Couldn't load action items", cx);
            let body = crate::i18n::t_resolved(
                "Your follow-ups are still saved. Try loading them again.",
                cx,
            );
            let retry = crate::i18n::t_resolved("Retry", cx);
            div()
                .id("action-items-error-state")
                .a11y_status(format!("{}. {}", title.text, body.text), true)
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(440.))
                        .px_6()
                        .py_8()
                        .rounded(radius::XL)
                        .border_1()
                        .border_color(colors.alert_border)
                        .bg(colors.card)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .text_center()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .max_w(px(360.))
                                .child(
                                    div()
                                        .text_sm()
                                        .line_height(px(20.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child(title.text),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .line_height(px(20.))
                                        .text_color(colors.muted_foreground)
                                        .child(body.text),
                                ),
                        )
                        .child(self.retry_button(retry, &colors, window, cx)),
                )
                .into_any_element()
        } else if visible.is_empty() {
            let (title_key, body_key) = self.filter.empty_state(!self.items.is_empty());
            let title = crate::i18n::t_resolved(title_key, cx);
            let body = crate::i18n::t_resolved(body_key, cx);
            div()
                .id("action-items-empty")
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(440.))
                        .px_6()
                        .py_8()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .text_center()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .max_w(px(360.))
                                .child(
                                    div()
                                        .id("action-items-empty-title")
                                        .a11y_heading(title.text, 2)
                                        .text_sm()
                                        .line_height(px(20.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child(title.text),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .line_height(px(20.))
                                        .text_color(colors.muted_foreground)
                                        .child(body.text),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .id("action-items-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(
                    visible
                        .iter()
                        .map(|item| self.row(item, &colors, window, cx)),
                )
                .into_any_element()
        };
        div()
            .id("action-items")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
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
            }))
            .size_full()
            .flex()
            .flex_col()
            .gap_5()
            .px_6()
            .pt_5()
            .pb_6()
            .child(self.header(&colors, window, cx))
            .when(
                !self.error.is_empty() && self.load_error.is_empty(),
                |view| {
                    let error = SharedString::from(self.error.clone());
                    view.child(
                        div()
                            .id("action-items-action-error")
                            .a11y_status(error.clone(), true)
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(radius::LG)
                            .border_1()
                            .border_color(colors.alert_border)
                            .bg(colors.alert)
                            .px_3()
                            .py_2()
                            .child(
                                svg()
                                    .path("product/AlertCircleIcon.svg")
                                    .size(px(15.))
                                    .text_color(colors.alert_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(px(16.))
                                    .text_color(colors.alert_foreground)
                                    .child(error),
                            ),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_5()
                    .items_start()
                    .child(div().flex_1().min_w_0().h_full().flex().child(list))
                    .when_some(selected, |row, item| {
                        row.child(self.detail(&item, &colors, window, cx))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use desktop_runtime::RuntimeHandle;
    use gpui::{Role, px};

    use super::{ActionItemsView, lookup_matches_selected_session};
    use crate::ui::a11y::TestA11yWindow;
    use crate::workspace::reminders::{Reminders, RemindersOverride, SETTING, SendError};

    #[test]
    fn stale_assignee_lookup_is_ignored_after_selection_changes() {
        assert!(!lookup_matches_selected_session(
            Some("current"),
            "previous"
        ));
        assert!(lookup_matches_selected_session(Some("current"), "current"));
    }

    /// Answers every send with `reply`, keeping what it was asked to send.
    struct Scripted {
        reply: Result<(), SendError>,
        asked: Mutex<Vec<(String, String)>>,
    }

    impl Reminders for Scripted {
        fn send(&self, title: &str, notes: &str) -> Result<(), SendError> {
            self.asked
                .lock()
                .unwrap()
                .push((title.into(), notes.into()));
            self.reply.clone()
        }
    }

    struct Inbox {
        window: TestA11yWindow<ActionItemsView>,
        reminders: Arc<Scripted>,
        runtime: RuntimeHandle,
        _directory: tempfile::TempDir,
    }

    impl Inbox {
        /// One action item from one meeting, loaded and selected.
        fn open(switch_on: bool, reply: Result<(), SendError>) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
                database: directory.path().join("reminders.sqlite"),
            })
            .unwrap();
            futures::executor::block_on(ready.receive()).unwrap();
            let seed = runtime
                .submit(move |services| async move {
                    sqlx::raw_sql(
                        "INSERT INTO sessions (id, title) VALUES ('launch', 'Launch review');
                         INSERT INTO action_items (id, source_type, source_id, text) VALUES
                         ('a', 'session_raw_note', 'launch', 'Send the deck');",
                    )
                    .execute(services.db.pool())
                    .await
                    .map_err(crate::meeting::model::failure)?;
                    sqlx::query("INSERT INTO app_settings (id, value_json) VALUES (?1, ?2)")
                        .bind(SETTING)
                        .bind(switch_on.to_string())
                        .execute(services.db.pool())
                        .await
                        .map(|_| ())
                        .map_err(crate::meeting::model::failure)
                })
                .unwrap();
            futures::executor::block_on(seed.receive()).unwrap();

            let reminders = Arc::new(Scripted {
                reply,
                asked: Mutex::default(),
            });
            let installed = reminders.clone();
            let view_runtime = runtime.clone();
            let window = TestA11yWindow::open(
                gpui::size(px(900.), px(600.)),
                move |cx| {
                    cx.set_global(crate::i18n::LocaleState::new("en"));
                    cx.set_global(RemindersOverride(installed));
                },
                move |_, cx| {
                    let mut view = ActionItemsView::new(view_runtime, cx);
                    view.activate(cx);
                    view
                },
            );
            let inbox = Self {
                window,
                reminders,
                runtime,
                _directory: directory,
            };
            inbox.settle(|view| view.loaded_item_ids().is_some());
            inbox
                .window
                .update_view(|view, _, cx| view.select("a".into(), cx));
            inbox
        }

        fn settle(&self, done: impl Fn(&ActionItemsView) -> bool) {
            for _ in 0..12_000 {
                self.window.platform.dispatcher.run_until_parked();
                if self.window.update_view(|view, _, _| done(view)) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the action items view did not settle");
        }

        fn press_send(&self) {
            let send = self
                .window
                .draw_tree()
                .find(Role::Button, "Send to Reminders")
                .id;
            self.window.press(send);
            self.settle(|view| !view.sending);
        }

        fn alerts(&self) -> usize {
            self.window.draw_tree().root().items(Role::Alert).len()
        }

        fn close(self) {
            futures::executor::block_on(self.runtime.shutdown()).unwrap();
        }
    }

    #[test]
    fn send_to_reminders_sends_the_item_with_its_meeting() {
        let inbox = Inbox::open(true, Ok(()));
        inbox.press_send();

        assert_eq!(
            *inbox.reminders.asked.lock().unwrap(),
            [("Send the deck".to_owned(), "Launch review".to_owned())]
        );
        inbox
            .window
            .draw_tree()
            .find(Role::Button, "Sent to Reminders");
        inbox.close();
    }

    #[test]
    fn the_send_button_is_absent_while_the_reminders_switch_is_off() {
        let inbox = Inbox::open(false, Ok(()));

        let tree = inbox.window.draw_tree();
        tree.find(Role::Button, "Open meeting");
        assert!(
            tree.try_find(Role::Button, "Send to Reminders").is_none(),
            "{}",
            tree.outline()
        );
        inbox.close();
    }

    #[test]
    fn refused_reminders_access_is_reported_and_the_item_stays_unsent() {
        let inbox = Inbox::open(true, Err(SendError::Denied));
        assert_eq!(inbox.alerts(), 0);
        inbox.press_send();

        assert_eq!(inbox.alerts(), 1);
        let tree = inbox.window.draw_tree();
        assert!(tree.try_find(Role::Button, "Sent to Reminders").is_none());
        assert!(!tree.find(Role::Button, "Send to Reminders").disabled());
        inbox.close();
    }
}
