//! The open-note dialog, opened by the
//! sidebar search button and Mod+K. `search` decides what it lists; this view draws it and owns
//! the notes snapshot, the persisted recently opened notes and the cmdk-style selection.

use std::{collections::VecDeque, sync::Arc, time::Duration};

use desktop_runtime::{
    CancellationToken, Generation, Reply, RuntimeHandle, SearchFilters, SearchOptions,
    SearchRequest, ServiceError, SessionId,
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Font, KeyDownEvent,
    ListAlignment, ListState, MouseButton, Pixels, Render, SharedString, Subscription, Task,
    TextRun, Window, div, list, prelude::*, px, svg,
};
use serde_json::json;

use super::{
    mutations::failure,
    navigation::Route,
    search::{self, MAX_RECENT, Move, Note, Row},
};
use crate::ui::a11y::Accessible;
use crate::ui::{
    input::{InputEvent, TextInput},
    theme::{radius, system_font, theme},
};

/// Local notes newest first (ties keep `created_at DESC, id`).
pub(super) const NOTES_QUERY: &str = "WITH base AS (
    SELECT id, substr(title,1,4096) AS title, created_at, event_id, owner_user_id, locked,
        CASE WHEN json_valid(event_json) THEN event_json END AS saved,
        CASE WHEN event_id <> '' OR event_json <> '' THEN 1 ELSE 0 END AS has_event
    FROM sessions WHERE deleted_at IS NULL
), linked AS (
    SELECT base.*, COALESCE(
        (SELECT e.id FROM events e WHERE e.id = base.event_id AND e.deleted_at IS NULL),
        (SELECT e.id FROM events e
            WHERE e.deleted_at IS NULL AND e.tracking_id_event <> ''
                AND e.calendar_id = COALESCE(json_extract(base.saved, '$.calendar_id'), '')
                AND e.tracking_id_event = json_extract(base.saved, '$.tracking_id')
            ORDER BY e.started_at, e.id LIMIT 1)) AS live
    FROM base
), local_sessions AS (
    SELECT linked.id, linked.title, linked.created_at, linked.has_event,
        COALESCE(CAST(CASE WHEN live IS NULL THEN json_extract(saved, '$.started_at')
            ELSE (SELECT started_at FROM events WHERE id = live) END AS TEXT), '') AS event_start,
        COALESCE(CAST(CASE WHEN live IS NULL THEN json_extract(saved, '$.ended_at')
            ELSE (SELECT ended_at FROM events WHERE id = live) END AS TEXT), '') AS event_end,
        CASE WHEN linked.locked <> 0
            OR EXISTS(SELECT 1 FROM session_documents d WHERE d.session_id = linked.id
                AND d.kind <> 'note' AND d.deleted_at IS NULL)
            OR EXISTS(SELECT 1 FROM transcripts t WHERE t.session_id = linked.id
                AND t.deleted_at IS NULL
                AND (trim(t.memo) <> '' OR (trim(t.words_json) <> '' AND trim(t.words_json) <> '[]')))
            OR EXISTS(SELECT 1 FROM session_attachments a WHERE a.session_id = linked.id
                AND a.deleted_at IS NULL)
            OR EXISTS(SELECT 1 FROM session_participants p WHERE p.session_id = linked.id
                AND p.source NOT IN ('auto', 'excluded')
                AND p.human_id <> linked.owner_user_id AND p.deleted_at IS NULL)
            OR EXISTS(SELECT 1 FROM session_tags st WHERE st.session_id = linked.id
                AND st.deleted_at IS NULL)
            OR EXISTS(SELECT 1 FROM app_settings ap
                WHERE ap.id = 'capture_lifecycle_pending:' || linked.id)
        THEN 1 ELSE 0 END AS has_related_content
    FROM linked
)
SELECT s.id, s.title, s.created_at, s.event_start, s.event_end, s.has_event, s.has_related_content,
        CASE WHEN s.has_related_content = 0 THEN COALESCE(
            (SELECT d.body FROM session_documents d
                WHERE d.session_id = s.id AND d.kind = 'note' AND d.deleted_at IS NULL
                ORDER BY CASE WHEN d.id = d.session_id THEN 0 ELSE 1 END, d.created_at, d.id LIMIT 1), '')
        ELSE '' END AS note_body,
        CASE WHEN s.has_related_content = 0 THEN COALESCE(
            (SELECT d.body_format FROM session_documents d
                WHERE d.session_id = s.id AND d.kind = 'note' AND d.deleted_at IS NULL
                ORDER BY CASE WHEN d.id = d.session_id THEN 0 ELSE 1 END, d.created_at, d.id LIMIT 1), '')
        ELSE '' END AS note_format
    FROM local_sessions s
ORDER BY julianday(s.created_at) DESC, s.created_at DESC, s.id";

/// The key the recently opened notes are stored under.
const RECENT_KEY: &str = "gpui_recent_sessions";

#[derive(Clone)]
pub enum PickerEvent {
    /// The destination, and whether it opens in a new tab.
    Open(Route, bool),
    Dismiss,
}

pub struct NotePicker {
    runtime: RuntimeHandle,
    input: Entity<TextInput>,
    notes: Arc<[Note]>,
    recent: VecDeque<SessionId>,
    /// Until the stored list is read, opened notes are kept in memory and not written back.
    restored: bool,
    active: Option<SessionId>,
    rows: Vec<Row>,
    selected: Option<usize>,
    list: ListState,
    /// Horizontal offset that centers the dialog over the main content instead of the window.
    offset: Pixels,
    generation: Generation,
    cancel: CancellationToken,
    search_task: Option<Task<()>>,
    /// Notes whose content matched `content_query`, with the matching line.
    content: Vec<(Note, Arc<str>)>,
    content_query: String,
    content_task: Option<Task<()>>,
    _subscription: Subscription,
    _locale_subscription: Subscription,
}

impl EventEmitter<PickerEvent> for NotePicker {}

impl Focusable for NotePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl NotePicker {
    pub fn new(runtime: RuntimeHandle, cx: &mut Context<Self>) -> Self {
        let placeholder = crate::i18n::t("Search notes and pages...", cx);
        let input = cx.new(|cx| {
            TextInput::new(placeholder, cx)
                .inline()
                .label("Search notes and pages")
        });
        let subscription = cx.subscribe(&input, |this, _, event, cx| {
            if let InputEvent::Changed = event {
                this.refilter(false, cx);
            }
        });
        let locale_subscription = cx.observe_global::<crate::i18n::LocaleState>(|this, cx| {
            let placeholder = crate::i18n::t("Search notes and pages...", cx);
            this.input.update(cx, |input, cx| {
                input.set_placeholder(placeholder);
                cx.notify();
            });
            this.refilter(true, cx);
        });
        let mut picker = Self {
            runtime,
            input,
            notes: Arc::from([]),
            recent: VecDeque::new(),
            restored: false,
            active: None,
            rows: Vec::new(),
            selected: None,
            list: ListState::new(0, ListAlignment::Top, px(320.)),
            offset: px(0.),
            generation: Generation::default(),
            cancel: CancellationToken::new(),
            search_task: None,
            content: Vec::new(),
            content_query: String::new(),
            content_task: None,
            _subscription: subscription,
            _locale_subscription: locale_subscription,
        };
        picker.refilter(false, cx);
        picker
    }

    /// Records an opened note.
    pub fn remember(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self.recent.front() == Some(&id) {
            return;
        }
        self.recent.retain(|existing| existing != &id);
        self.recent.push_front(id);
        self.recent.truncate(MAX_RECENT);
        if self.restored {
            self.save_recent(cx);
        }
    }

    pub fn open(
        &mut self,
        offset: Pixels,
        active: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.offset = offset;
        self.active = active;
        self.input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
        self.input.focus_handle(cx).focus(window, cx);
        self.refilter(false, cx);
        self.load(cx);
    }

    /// Reads the notes and, the first time, the stored recently opened notes.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        let generation = self.generation.advance();
        let active = self.active.clone();
        let locale = crate::i18n::current_locale(cx).to_owned();
        let now = chrono::Utc::now();
        let notes = self
            .runtime
            .read(self.cancel.clone(), move |services| async move {
                let rows = services
                    .executor
                    .execute(NOTES_QUERY.into(), Vec::new())
                    .await
                    .map_err(failure)?;
                Ok(rows
                    .iter()
                    .filter(|row| {
                        let id = row["id"].as_str().unwrap_or_default();
                        if active.as_ref().is_some_and(|open| open.0.as_ref() == id) {
                            return true;
                        }
                        let has_content = row["has_related_content"].as_i64().unwrap_or(0) != 0
                            || desktop_runtime::has_note_body_content(
                                row["note_body"].as_str().unwrap_or_default(),
                                row["note_format"].as_str().unwrap_or_default(),
                            );
                        !super::timeline::is_empty_past_session_fields(
                            super::timeline::SessionActivity {
                                title: row["title"].as_str().unwrap_or_default(),
                                created_at: row["created_at"].as_str().unwrap_or_default(),
                                event_start: row["event_start"].as_str().unwrap_or_default(),
                                event_end: row["event_end"].as_str().unwrap_or_default(),
                                has_event: row["has_event"].as_i64().unwrap_or(0) != 0,
                                has_content,
                            },
                            now,
                            &locale,
                        )
                    })
                    .map(|row| {
                        let id = row["id"].as_str().unwrap_or_default();
                        Note {
                            route: Route::Session(SessionId(id.into())),
                            title: row["title"].as_str().unwrap_or_default().into(),
                        }
                    })
                    .collect::<Arc<[Note]>>())
            });
        let stored = (!self.restored).then(|| load_recent(&self.runtime, self.cancel.clone()));
        cx.spawn(async move |this, cx| {
            let notes = match notes {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let stored = match stored {
                Some(Ok(reply)) => Some(reply.receive().await),
                Some(Err(error)) => Some(Err(error)),
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                match stored {
                    Some(Ok(stored)) if !this.restored => {
                        let opened = this.recent.len();
                        this.recent.extend(stored);
                        let mut seen = std::collections::HashSet::new();
                        this.recent.retain(|id| seen.insert(id.clone()));
                        this.recent.truncate(MAX_RECENT);
                        this.restored = true;
                        if opened > 0 {
                            this.save_recent(cx);
                        }
                    }
                    Some(Err(ServiceError::Cancelled)) | Some(Ok(_)) | None => {}
                    Some(Err(error)) => {
                        tracing::warn!(%error, "recently opened notes could not be read")
                    }
                }
                match notes {
                    Ok(notes) => this.notes = notes,
                    Err(ServiceError::Cancelled) => return,
                    Err(error) => tracing::warn!(%error, "open-note dialog could not read notes"),
                }
                this.refilter(true, cx);
            });
        })
        .detach();
    }

    fn save_recent(&self, cx: &mut Context<Self>) {
        let reply = save_recent(&self.runtime, self.recent.iter().cloned().collect());
        cx.background_spawn(async move {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::warn!(%error, "recently opened notes were not saved");
            }
        })
        .detach();
    }

    /// Rebuilds the rows. A new query selects the first item, as cmdk does; a reload keeps the
    /// selected item when it is still listed.
    fn refilter(&mut self, keep: bool, cx: &mut Context<Self>) {
        let recent = self.recent.iter().cloned().collect::<Vec<_>>();
        let text = self.input.read(cx).buffer.text.clone();
        let rows =
            search::rows_for_locale(&self.notes, &recent, &text, crate::i18n::current_locale(cx));
        let query = text.trim().to_owned();
        if query != self.content_query {
            self.content.clear();
            self.content_query = query.clone();
            self.search_content(query, cx);
        }
        let rows = search::with_content_matches(rows, self.content.clone());
        let key = self
            .selected
            .filter(|_| keep)
            .and_then(|index| self.rows.get(index))
            .and_then(Row::key);
        let kept = key.and_then(|key| rows.iter().position(|row| row.key().as_ref() == Some(&key)));
        let old = self.rows.len();
        self.rows = rows;
        self.selected = kept.or_else(|| search::step(&self.rows, None, Move::Next));
        if keep {
            self.list.splice(0..old, self.rows.len());
        } else {
            self.list.reset(self.rows.len());
            let has_query = !self.input.read(cx).buffer.text.trim().is_empty();
            if has_query {
                self.search_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(300))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.input.read(cx).buffer.text.trim().is_empty() {
                            return;
                        }
                        let mut result_count = 0usize;
                        let mut entity_types = std::collections::BTreeSet::new();
                        for row in &this.rows {
                            match row {
                                Row::Page(_) => {
                                    result_count += 1;
                                    entity_types.insert("page");
                                }
                                Row::Note { .. } | Row::Match { .. } => {
                                    result_count += 1;
                                    entity_types.insert("session");
                                }
                                Row::Heading { .. } | Row::Gap => {}
                            }
                        }
                        let entity_types: Vec<&'static str> = entity_types.into_iter().collect();
                        crate::telemetry::track(
                            "search_performed",
                            &[
                                ("entry_point", json!("open_note_dialog")),
                                ("result_count", json!(result_count)),
                                ("entity_types", json!(entity_types)),
                            ],
                        );
                    });
                }));
            } else {
                self.search_task = None;
            }
        }
        cx.notify();
    }

    /// Searches what was said and written in every note, off the UI thread, a moment after
    /// typing stops. Title matches show at once; these join them when they arrive.
    fn search_content(&mut self, query: String, cx: &mut Context<Self>) {
        self.content_task = None;
        if query.is_empty() {
            return;
        }
        let runtime = self.runtime.clone();
        self.content_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let request = SearchRequest {
                query: desktop_runtime::escape_literal_query(&query),
                collection: None,
                filters: SearchFilters {
                    doc_type: Some("session".into()),
                    ..SearchFilters::default()
                },
                limit: 20,
                // The matching line comes back only when asked for.
                options: SearchOptions {
                    snippets: Some(true),
                    snippet_max_chars: Some(140),
                    ..SearchOptions::default()
                },
            };
            let Ok(result) =
                crate::chat::search::query(&runtime, request, CancellationToken::new()).await
            else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.content_query != query {
                    return;
                }
                this.content = result
                    .hits
                    .into_iter()
                    .filter_map(|hit| {
                        let route = Route::Session(SessionId(hit.document.id.as_str().into()));
                        let note = this.notes.iter().find(|note| note.route == route)?.clone();
                        let line = hit
                            .content_snippet
                            .map(|snippet| snippet.fragment)
                            .unwrap_or_default();
                        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
                        Some((note, Arc::from(line)))
                    })
                    .take(8)
                    .collect();
                this.refilter(true, cx);
            });
        }));
    }

    fn select(&mut self, movement: Move) {
        self.selected = search::step(&self.rows, self.selected, movement);
        let Some(selected) = self.selected else {
            return;
        };
        // cmdk also reveals the group heading above a group's first item.
        if let Some(Row::Heading { .. }) = selected.checked_sub(1).map(|index| &self.rows[index]) {
            self.list.scroll_to_reveal_item(selected - 1);
        }
        self.list.scroll_to_reveal_item(selected);
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.selected.and_then(|index| self.rows.get(index))
            && let Some((route, new_tab)) = row.destination()
        {
            let result_type = match row {
                Row::Page(_) => "page",
                Row::Note { .. } => "session",
                Row::Match { .. } => "session_content",
                Row::Heading { .. } | Row::Gap => "unknown",
            };
            let had_query = !self.input.read(cx).buffer.text.trim().is_empty();
            crate::telemetry::track(
                "search_result_opened",
                &[
                    ("entry_point", json!("open_note_dialog")),
                    ("result_type", json!(result_type)),
                    ("had_query", json!(had_query)),
                ],
            );
            cx.emit(PickerEvent::Open(route, new_tab));
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).buffer.marked.is_some() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let (down, up) = if modifiers.platform {
            (Move::Last, Move::First)
        } else if modifiers.alt {
            (Move::NextGroup, Move::PreviousGroup)
        } else {
            (Move::Next, Move::Previous)
        };
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(PickerEvent::Dismiss),
            "enter" => self.choose(cx),
            "down" => self.select(down),
            "up" => self.select(up),
            "n" | "j" if modifiers.control => self.select(Move::Next),
            "p" | "k" if modifiers.control => self.select(Move::Previous),
            "home" => self.select(Move::First),
            "end" => self.select(Move::Last),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let muted = colors.muted_foreground;
        let (icon, title, title_locale, hint): (&'static str, SharedString, _, _) =
            match &self.rows[index] {
                Row::Heading { label, separator } => {
                    let heading = crate::i18n::t_resolved(label, cx);
                    return div()
                        .id(index)
                        .a11y_heading(heading.text, 3)
                        .a11y_language(heading.locale)
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .when(*separator, |view| {
                            view.child(div().mx_2().h(px(1.)).bg(colors.accent))
                        })
                        .child(
                            div()
                                .px_2()
                                .py(px(6.))
                                .flex()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .font_weight(crate::ui::theme::MEDIUM)
                                .text_color(muted)
                                .children(tracked(&heading.text.to_uppercase(), 12., window, cx)),
                        )
                        .into_any_element();
                }
                Row::Gap => return div().h(px(6.)).into_any_element(),
                Row::Page(page) => {
                    let page_label = crate::i18n::t_resolved(page.label, cx);
                    (
                        page.icon,
                        SharedString::new_static(page_label.text),
                        page_label.locale,
                        search::hint(*page).map(|hint| crate::i18n::t(hint, cx)),
                    )
                }
                Row::Match { note, snippet } => {
                    let title: SharedString = if note.title.is_empty() {
                        crate::i18n::t_shared("Untitled", cx)
                    } else {
                        note.title.clone().into()
                    };
                    let snippet = SharedString::from(snippet.to_string());
                    return div()
                        .id(index)
                        .a11y_option(title.clone(), self.selected == Some(index))
                        .w_full()
                        .flex()
                        .items_start()
                        .gap_3()
                        .px_3()
                        .py(px(9.))
                        .rounded(radius::CONTROL)
                        .cursor_pointer()
                        .when(self.selected == Some(index), |view| {
                            view.bg(colors.accent.opacity(0.6))
                        })
                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                            if this.selected != Some(index) {
                                this.selected = Some(index);
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = Some(index);
                            this.choose(cx);
                        }))
                        .child(
                            svg()
                                .path("workspace/FileTextIcon.svg")
                                .mt(px(2.))
                                .size(px(16.))
                                .flex_shrink_0()
                                .text_color(muted),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(14.))
                                        .line_height(px(20.))
                                        .text_color(colors.foreground)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .line_height(px(16.))
                                        .text_color(muted)
                                        .child(snippet),
                                ),
                        )
                        .into_any_element();
                }
                Row::Note { note, .. } => {
                    let (note_title, locale) = if note.title.is_empty() {
                        let untitled = crate::i18n::t_resolved("Untitled", cx);
                        (SharedString::new_static(untitled.text), untitled.locale)
                    } else {
                        (note.title.clone().into(), crate::i18n::SOURCE_LOCALE)
                    };
                    ("workspace/FileTextIcon.svg", note_title, locale, None)
                }
            };
        div()
            .id(index)
            .a11y_option(title.clone(), self.selected == Some(index))
            .a11y_language(title_locale)
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py(px(10.))
            .rounded(radius::CONTROL)
            .text_size(px(14.))
            .line_height(px(20.))
            .text_color(muted)
            .cursor_pointer()
            .when(self.selected == Some(index), |view| {
                view.bg(colors.accent.opacity(0.6))
            })
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected != Some(index) {
                    this.selected = Some(index);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(index);
                this.choose(cx);
            }))
            .child(
                svg()
                    .path(icon)
                    .size(px(16.))
                    .flex_shrink_0()
                    .text_color(muted),
            )
            .child(div().min_w_0().truncate().child(title))
            .when_some(hint, |view, hint| {
                view.child(
                    div()
                        .ml_auto()
                        .flex_shrink_0()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .child(hint),
                )
            })
            .into_any_element()
    }
}

/// Wide tracking (0.05em): GPUI text runs have no letter spacing, so each letter is laid
/// out at its own advance plus the tracking.
fn tracked(text: &str, size: f32, window: &Window, cx: &App) -> Vec<gpui::Div> {
    let font = Font {
        weight: crate::ui::theme::MEDIUM,
        ..gpui::font(system_font(cx))
    };
    text.chars()
        .map(|letter| {
            let letter = SharedString::from(letter.to_string());
            let run = TextRun {
                len: letter.len(),
                font: font.clone(),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let advance = window
                .text_system()
                .shape_line(letter.clone(), px(size), &[run], None)
                .width;
            div().flex_none().w(advance + px(size * 0.05)).child(letter)
        })
        .collect()
}

/// The row heights: 16px headings padded by 6px (plus the separator's 1px and 12px gap),
/// 20px items padded by 10px and the group gap.
fn row_height(row: &Row) -> f32 {
    match row {
        Row::Heading { separator, .. } => 28. + if *separator { 13. } else { 0. },
        Row::Page(_) | Row::Note { .. } => 40.,
        Row::Match { .. } => 58.,
        Row::Gap => 6.,
    }
}

/// The stored recently opened notes, newest first. Malformed storage reads as
/// empty and is replaced by the next save.
pub(super) fn load_recent(
    runtime: &RuntimeHandle,
    cancel: CancellationToken,
) -> desktop_runtime::Result<Reply<Vec<SessionId>>> {
    runtime.read(cancel, |services| async move {
        let raw = services
            .executor
            .execute(
                "SELECT value_json FROM app_settings WHERE id = ?".into(),
                vec![json!(RECENT_KEY)],
            )
            .await
            .map_err(failure)?
            .first()
            .and_then(|row| row["value_json"].as_str().map(str::to_owned));
        Ok(raw
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|id| !id.is_empty())
            .take(MAX_RECENT)
            .map(|id| SessionId(id.into()))
            .collect())
    })
}

pub(super) fn save_recent(
    runtime: &RuntimeHandle,
    recent: Vec<SessionId>,
) -> desktop_runtime::Result<Reply<()>> {
    let value = json!(recent.iter().map(|id| id.0.as_ref()).collect::<Vec<_>>()).to_string();
    runtime.submit(move |services| async move {
        services
            .executor
            .execute(
                "INSERT INTO app_settings (id, value_json, updated_at) VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at".into(),
                vec![json!(RECENT_KEY), json!(value)],
            )
            .await
            .map(|_| ())
            .map_err(failure)
    })
}

impl Drop for NotePicker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Render for NotePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let muted = colors.muted_foreground;
        let viewport = window.viewport_size();
        let width = viewport.width.min(px(512.));
        let top = viewport.height * 0.15;
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .border_b_1()
            .border_color(colors.border.opacity(0.6))
            .px_4()
            .py_3()
            .child(
                svg()
                    .path("Search01Icon.svg")
                    .size(px(16.))
                    .flex_shrink_0()
                    .text_color(muted),
            )
            // The shared input is 24px tall; the line is 20px.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .child(self.input.clone()),
            )
            .child({
                let close = crate::i18n::t_resolved("Close", cx);
                div()
                    .id("close-open-note-dialog")
                    .a11y_button(close.text)
                    .a11y_language(close.locale)
                    .size(px(20.))
                    .rounded(radius::CONTROL)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(colors.accent.opacity(0.8))
                    .child(
                        svg()
                            .path("product/XIcon.svg")
                            .size(px(12.))
                            .text_color(muted),
                    )
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismiss)))
            });
        let results = if self.rows.is_empty() {
            let empty_text = crate::i18n::t_resolved("No results found.", cx);
            div()
                .p_2()
                .child(crate::i18n::locale_scope(
                    "open-note-empty-locale",
                    empty_text.locale,
                    div()
                        .id("open-note-empty")
                        .a11y_status(empty_text.text, false)
                        .py_6()
                        .text_center()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .text_color(muted)
                        .child(empty_text.text),
                ))
                .into_any_element()
        } else {
            // At most 320px, including the list's 8px padding.
            let height = self.rows.iter().map(row_height).sum::<f32>() + 16.;
            div()
                .id("open-note-results")
                .a11y_group(gpui::Role::ListBox, "Notes and pages")
                .w_full()
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, index: usize, window, cx| {
                            this.render_row(index, window, cx)
                        }),
                    )
                    .w_full()
                    .h(px(height.min(320.)))
                    .p_2(),
                )
                .into_any_element()
        };
        // The input keeps focus while the arrows move the highlight, as in a combobox.
        // GPUI follows an active descendant only inside the focused element, so a polite live
        // region reads the highlighted row instead.
        let highlighted = self.selected.and_then(|index| match &self.rows[index] {
            Row::Page(page) => Some(crate::i18n::t_shared(page.label, cx)),
            Row::Note { note, .. } => Some(if note.title.is_empty() {
                crate::i18n::t_shared("Untitled", cx)
            } else {
                SharedString::from(note.title.clone())
            }),
            _ => None,
        });
        let dialog_title = crate::i18n::t_resolved("Search notes and pages...", cx);
        let dialog = div()
            .id("open-note-dialog")
            .a11y_dialog(dialog_title.text)
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::black().opacity(0.2))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismiss)),
            )
            .capture_key_down(cx.listener(Self::key))
            // The app keeps the top of the overlay as a window drag region that does not close.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(top)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        cx.stop_propagation();
                        window.start_window_move();
                    }),
            )
            .child(
                div()
                    .absolute()
                    .top(top)
                    .left((viewport.width - width) / 2. + self.offset)
                    .w(width)
                    .px_4()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .rounded(radius::XL)
                            .overflow_hidden()
                            .border_1()
                            .border_color(colors.border.opacity(0.8))
                            .bg(colors.background)
                            .child(header)
                            .child(results)
                            .when_some(highlighted, |view, title| {
                                view.child(
                                    div().id("open-note-highlight").a11y_status(title, false),
                                )
                            }),
                    ),
            );
        crate::ui::motion::fade("open-note-fade", dialog)
    }
}
