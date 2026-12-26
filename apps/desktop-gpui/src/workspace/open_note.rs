pub(super) mod brief;
mod details;
mod event_contacts;
mod export_modal;
mod meeting_info;
pub(super) mod meeting_records;
mod memo;
mod summary;
mod versions;

pub use meeting_info::Clock;
pub(crate) use meeting_info::description as event_description;
#[cfg(test)]
pub(crate) use meeting_info::description_links as event_description_links;
pub(crate) use summary::{SummaryEvent, SummaryJobs};

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use desktop_runtime::{
    CancellationToken, DocumentId, DocumentSnapshot, Generation, OpenSession, RenameSession,
    RuntimeHandle, SessionId,
};
use gpui::{
    Animation, AnimationExt, AnyElement, AnyView, Context, Entity, EventEmitter, FocusHandle,
    Focusable, Hsla, MouseButton, MouseDownEvent, Pixels, Point, Render, SharedString,
    Subscription, Task, Window, canvas, div, prelude::*, px, svg,
};
use serde_json::{Value, json};

use super::{
    folder_picker::{FolderPicker, FolderPickerEvent},
    library::{OpenNote, folder_label},
    navigation::Route,
    resource_list::{self, Glyph},
    templates::{self, Library, Template},
};
use crate::application::retry::{self, Offer};
use crate::ui::a11y::Accessible;
use crate::{
    application::toasts,
    contracts::{EditorEvent, EditorInit, LaneContext, MeetingIntent, WorkspaceEvent},
    editor::{
        EditorPane,
        find::{FindBar, FindTarget},
        holds::NoteHolds,
        menu::EditorRequest,
        persistence::Flush,
        title::first_line_title,
        transcript::{TranscriptEvent, TranscriptView},
    },
    meeting::{
        MeetingServices,
        live::{LiveState, SessionMode},
        player_view::PlayerView,
        upload::{self, Job, UploadEvent, Uploads},
        widgets::{dancing_sticks, spinner},
    },
    ui::{
        input::{InputEvent, TextInput},
        theme::{Theme, radius, theme},
    },
};
use export_modal::{ExportEvent, ExportModal};
use meeting_info::{MeetingInfo, MeetingInfoEvent};

pub struct NoteView {
    runtime: RuntimeHandle,
    title: Entity<TextInput>,
    current: Option<Arc<OpenSession>>,
    content: Option<AnyView>,
    message: String,
    busy: bool,
    loading: bool,
    generation: Generation,
    cancellation: CancellationToken,
    rename_pending: bool,
    rename_error: bool,
    rename_waiters: Vec<futures::channel::oneshot::Sender<desktop_runtime::Result<()>>>,
    /// A newer stored session found while a title draft kept `current` as its base, paired with
    /// that base. Discarding the draft takes the newer one while `current` is still the base.
    newer_session: Option<(Arc<OpenSession>, Arc<OpenSession>)>,
    /// The open session's live capture mode.
    mode: SessionMode,
    /// Saved audio for the open session, which enables the transcript tab and its player.
    audio: Option<PathBuf>,
    /// The open session's upload or batch transcription.
    batch: Option<Job>,
    /// Whether the open note has content, read when the note menu opens.
    menu_note_content: bool,
    /// The memo editor had focus when the skeleton hid it; it gets focus back once details arrive.
    refocus_memo: bool,
    /// Subscriptions owned by the active `TranscriptView` (Resume recording and draft-state observer).
    transcript_events: Vec<Subscription>,
    /// Cached `(has_blocking_drafts, edit_mode)` from `self.transcript` so the Transcript tab stays
    /// reachable whenever conflicted or unsaved drafts exist and the header toggle stays in sync.
    transcript_state: (bool, bool),
    player: Option<Entity<PlayerView>>,
    menu: bool,
    menu_index: Option<usize>,
    menu_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    details: Details,
    view: Option<NoteTab>,
    /// Every summary editor opened for the shown note, kept until another note shows.
    summary_editors: HashMap<DocumentId, SummaryEditor>,
    /// Held true between `flush_summaries(true)` and `resume_summaries`, so editors recreated
    /// while writers are paused also start read-only.
    summaries_read_only: bool,
    transcript: Option<Entity<TranscriptView>>,
    details_task: Option<Task<()>>,
    /// The note whose details watch started while it was locked, so it read no bodies; a
    /// render after the reveal restarts it.
    details_gated: Option<SessionId>,
    compact_folder: bool,
    model: Option<summary::ModelState>,
    picker: Option<summary::TemplatePicker>,
    templates: Arc<Library>,
    templates_cancel: CancellationToken,
    /// A template applied to the memo, recorded on it once saved.
    memo_template: Option<(SessionId, Arc<str>)>,
    memo_saved: Option<Subscription>,
    edited_notes: HashSet<SessionId>,
    folder_picker: Entity<FolderPicker>,
    folder_open: bool,
    folder_chip_hovered: bool,
    clock: Clock,
    floating_bar_enabled: bool,
    /// A transcript position requested by a source citation before this note opened.
    pending_transcript_position: Option<(SessionId, i64)>,
    /// The window's Always on Top state, read when the menu opens; `None` when unknown.
    always_on_top: Option<bool>,
    /// The open "Meeting info" submenu.
    meeting_info: Option<(Entity<MeetingInfo>, Subscription)>,
    export: Option<(Entity<ExportModal>, Subscription)>,
    /// A note view tab's right-click menu, under the tab.
    tab_menu: Option<(Point<Pixels>, TabMenu)>,
    /// The active tab's window bounds, measured each paint, so its menu opens below it.
    active_tab: std::rc::Rc<std::cell::Cell<gpui::Bounds<Pixels>>>,
    pending_edits: Entity<super::edit_review::PendingEdits>,
    versions: versions::Versions,
    /// Shown in its own window, which has no "Open in new window" and clears the traffic lights.
    standalone: bool,
    /// Whether the main window's sidebar is open; when it is collapsed its toggle sits over the header.
    sidebar_expanded: bool,
    /// The note whose recording was asked for here and is still getting ready.
    starting: Option<SessionId>,
    /// A pause/resume acknowledgement is pending; ignore repeated presses until it lands.
    pause_pending: bool,
    /// Error text last set by the pause control, cleared when a later request succeeds.
    pause_error: Option<String>,
    /// The ⌘F / ⌘H find & replace bar over the shown tab.
    find: Entity<FindBar>,
    /// The open note's pre-meeting brief sources, and a brief being written.
    brief: Option<Arc<brief::Brief>>,
    brief_job: Option<brief::BriefJob>,
    _subscriptions: Vec<Subscription>,
}

/// A summary tab's editor. It outlives switching tabs, so a draft whose save failed stays
/// until it is resolved, and the note's guards and flushes see it like the memo's.
struct SummaryEditor {
    editor: Entity<EditorPane>,
    /// The first line as last saved: only an edit of that line renames the note, so a save
    /// after a header rename does not rename it back.
    heading: Option<String>,
    /// Highest `SaveJournal::saved().0` sequence already checked for a heading rename.
    applied_save_seq: u64,
    /// Mirrors the editor's save conflict for the note's banner.
    conflict: bool,
    _subscriptions: [Subscription; 3],
}

/// The right-click menus of the active Memos and Summary tabs.
#[derive(Clone, Debug, PartialEq)]
enum TabMenu {
    Memo,
    Summary(Arc<str>),
}

impl EventEmitter<WorkspaceEvent> for NoteView {}
/// A summary editor's links, mentions and task chips, routed like the memo's.
impl EventEmitter<EditorEvent> for NoteView {}
impl EventEmitter<EditorRequest> for NoteView {}

#[derive(Clone)]
pub enum NoteEvent {
    Opened(Arc<OpenSession>),
    Failed,
    TitleUpdated(Arc<OpenSession>),
    RenameFailed,
    /// A library operation (move, delete, open in window) started from the note header.
    Request(OpenNote),
    /// The summary template picker's "See all templates" and "Create new template".
    OpenTemplates,
    /// A route opened in a new tab, like a participant's contact or "See all folders".
    Open(Route),
    /// "Open the recording bar" brings the live meeting's floating bar forward.
    OpenFloatingPanel,
    /// The pending-edits banner's "Review memo" / "Review clean notes".
    OpenReview(Arc<str>),
}

impl EventEmitter<NoteEvent> for NoteView {}

/// What the open note's header needs beyond the session row, kept live by one watch.
#[derive(Default)]
struct Details {
    folder: String,
    folder_path: Arc<str>,
    folder_icon: Option<Glyph>,
    /// The memo document's stored body and format, for its tab's Copy.
    memo: (String, String),
    event_ended: bool,
    has_transcript: bool,
    summaries: Vec<DocumentSnapshot>,
    /// Each visible summary's stored title and template, for its tab.
    summary_meta: HashMap<Arc<str>, (Arc<str>, Arc<str>)>,
    /// The calendar event's title and description, and its participant count, which pick
    /// the memo's suggested templates.
    event_text: String,
    participants: usize,
    is_welcome: Option<bool>,
    lock_row: Option<(&'static str, &'static str, bool)>,
    /// The session's `metadata_json`, read for the recording gaps it records.
    metadata_json: String,
}

/// The note's views, in switcher order: the three versions of the meeting (summaries, the
/// clean copy and the full transcript), then the person's own notes.
#[derive(Clone, Debug, Eq, PartialEq)]
enum NoteTab {
    Summary(Arc<str>),
    CleanCopy,
    Transcript,
    Memos,
}

fn value_has_non_empty_text(node: &Value) -> bool {
    node.get("text")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
        || node
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|children| children.iter().any(value_has_non_empty_text))
}

fn snapshot_has_content(snapshot: &DocumentSnapshot) -> bool {
    if snapshot.body_format.as_ref() == "prosemirror_json" {
        serde_json::from_str::<Value>(snapshot.body.as_ref())
            .is_ok_and(|doc| value_has_non_empty_text(&doc))
    } else {
        !snapshot.body.trim().is_empty()
    }
}

fn note_tabs(summaries: &[Arc<str>], transcript: bool) -> Vec<NoteTab> {
    let mut tabs: Vec<NoteTab> = summaries.iter().cloned().map(NoteTab::Summary).collect();
    if transcript {
        tabs.push(NoteTab::CleanCopy);
        tabs.push(NoteTab::Transcript);
    }
    tabs.push(NoteTab::Memos);
    tabs
}

/// A missing choice opens the first summary, and a
/// live recording only keeps a choice that is still available.
fn current_tab(chosen: Option<&NoteTab>, live: bool, tabs: &[NoteTab]) -> NoteTab {
    let first_summary = tabs
        .iter()
        .find(|tab| matches!(tab, NoteTab::Summary(_)))
        .cloned();
    match chosen {
        Some(tab) if tabs.contains(tab) => tab.clone(),
        Some(NoteTab::Summary(_)) if !live => first_summary.unwrap_or(NoteTab::Memos),
        Some(_) => NoteTab::Memos,
        None if live => NoteTab::Memos,
        None => first_summary.unwrap_or(NoteTab::Memos),
    }
}

/// Untouched
/// placeholder summaries hide behind real ones, and a finished transcript always offers one.
fn summary_ids(details: &[Value], session: &SessionId, transcript_done: bool) -> Vec<Arc<str>> {
    let placeholder = |row: &Value| {
        row["kind"] == "summary"
            && row["template_id"] == ""
            && row["body"] == ""
            && row["title"] == "Summary"
            && row["created_at"] == row["updated_at"]
            && row["generation_metadata_json"] == "{}"
    };
    let ids: Vec<Arc<str>> = details
        .iter()
        .filter(|row| !placeholder(row) || details.iter().all(&placeholder))
        .filter_map(|row| row["id"].as_str().map(Into::into))
        .collect();
    if ids.is_empty() && transcript_done {
        vec![format!("summary:{}", session.0).into()]
    } else {
        ids
    }
}

/// Text or non-text content beyond a synthesized title heading.
pub(crate) fn summary_has_content(body: &str, title: &str) -> bool {
    const TEXT_CONTAINER_TYPES: &[&str] = &[
        "doc",
        "heading",
        "paragraph",
        "text",
        "codeBlock",
        "blockquote",
        "bulletList",
        "orderedList",
        "listItem",
    ];
    fn collect_text(node: &Value) -> String {
        let own = node["text"].as_str().unwrap_or_default();
        let children = node["content"]
            .as_array()
            .map(|children| children.iter().map(collect_text).collect::<String>())
            .unwrap_or_default();
        format!("{own}{children}")
    }
    fn has_meaningful_content(node: &Value) -> bool {
        if node["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
        {
            return true;
        }
        let Some(node_type) = node["type"].as_str() else {
            return true;
        };
        if !TEXT_CONTAINER_TYPES.contains(&node_type) {
            return true;
        }
        node["content"]
            .as_array()
            .is_some_and(|children| children.iter().any(has_meaningful_content))
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return false;
    }
    if !trimmed.starts_with('{') {
        return true;
    }
    let Ok(doc) = serde_json::from_str::<Value>(trimmed) else {
        return true;
    };
    if !doc.is_object() || doc["type"] != "doc" {
        return true;
    }
    let blocks = doc["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let synthesized_title = blocks.first().is_some_and(|first| {
        !title.trim().is_empty()
            && first["type"] == "heading"
            && first["attrs"].as_object().is_some_and(|attrs| {
                attrs.len() == 1 && attrs.get("level").and_then(Value::as_i64) == Some(1)
            })
            && collect_text(first).trim() == title.trim()
            && !first["content"].as_array().is_some_and(|children| {
                children.iter().any(|child| {
                    child["type"] != "text"
                        || child["text"].as_str().is_none_or(|t| t.trim().is_empty())
                        || child["marks"]
                            .as_array()
                            .is_some_and(|marks| !marks.is_empty())
                })
            })
    });
    blocks[usize::from(synthesized_title)..]
        .iter()
        .any(has_meaningful_content)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MenuAction {
    MeetingInfo,
    VersionHistory,
    Listen,
    Retranscribe,
    UploadAudio,
    UploadTranscript,
    ShowAudio,
    Export,
    OpenWindow,
    FloatingPanel,
    AlwaysOnTop,
    Delete,
    Lock,
}

struct MenuItem {
    action: MenuAction,
    icon: &'static str,
    label: &'static str,
    disabled: bool,
    /// Shows a trailing check (Always on Top).
    checked: bool,
    separator_before: bool,
}

impl MenuItem {
    fn new(action: MenuAction, icon: &'static str, label: &'static str) -> Self {
        Self {
            action,
            icon,
            label,
            disabled: false,
            checked: false,
            separator_before: false,
        }
    }

    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// The overflow menu groups, in order; an empty group adds no separator.
fn menu_rows(groups: Vec<Vec<MenuItem>>) -> Vec<MenuItem> {
    let mut rows = Vec::new();
    for group in groups.into_iter().filter(|group| !group.is_empty()) {
        let separator = !rows.is_empty();
        for (index, mut item) in group.into_iter().enumerate() {
            item.separator_before = separator && index == 0;
            rows.push(item);
        }
    }
    rows
}

/// Stored Markdown as is, TipTap JSON converted.
fn stored_markdown(body: &str, format: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if format == "markdown" || !trimmed.starts_with('{') {
        return trimmed.to_owned();
    }
    serde_json::from_str::<Value>(trimmed)
        .ok()
        .and_then(|doc| takeaway_tiptap::tiptap_json_to_md(&doc).ok())
        .map(|markdown| markdown.trim().to_owned())
        .unwrap_or_default()
}

/// The view `forward` (or back) from `current`, wrapping around.
fn adjacent_tab(tabs: &[NoteTab], current: &NoteTab, forward: bool) -> Option<NoteTab> {
    let index = tabs.iter().position(|tab| tab == current)?;
    let next = if forward {
        (index + 1) % tabs.len()
    } else {
        (index + tabs.len() - 1) % tabs.len()
    };
    tabs.get(next).cloned()
}

impl NoteView {
    pub fn new(runtime: RuntimeHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title_placeholder = crate::i18n::t("Untitled", cx);
        let title_label = crate::i18n::t("Session title", cx);
        let title = cx.new(|cx| {
            TextInput::new(title_placeholder, cx)
                .inline()
                .breadcrumb()
                .label(title_label)
        });
        let input = cx.subscribe_in(&title, window, |this, _, event, window, cx| {
            match event {
                InputEvent::Submitted => {
                    if !this.summaries_read_only {
                        this.rename(cx);
                    }
                    window.blur(cx);
                }
                InputEvent::Rejected => {
                    this.message = "Title input is limited to 4096 bytes.".into()
                }
                InputEvent::Changed => {}
            }
            cx.notify();
        });
        let blur = cx.on_blur(&title.focus_handle(cx), window, |this, _, cx| {
            if !this.summaries_read_only {
                this.rename(cx);
            }
        });
        let uploads = Uploads::global(cx);
        let summary_jobs = summary::SummaryJobs::global(cx);
        let mut subscriptions = vec![
            input,
            blur,
            cx.observe_global::<crate::i18n::LocaleState>(|this, cx| {
                let placeholder = crate::i18n::t("Untitled", cx);
                this.title.update(cx, |input, cx| {
                    input.set_placeholder(placeholder);
                    cx.notify();
                });
                cx.notify();
            }),
            cx.observe_global::<MeetingServices>(|this, cx| this.load_audio(cx)),
            cx.observe_global::<NoteHolds>(|this, cx| this.hold_title(cx)),
            cx.observe_global::<retry::Waiting>(|_, cx| cx.notify()),
            cx.observe(&uploads, |this, _, cx| this.sync_batch(cx)),
            cx.subscribe(&uploads, |this, _, event, cx| match event {
                UploadEvent::AudioChanged(session) => {
                    if this.current.as_ref().map(|current| &current.summary.id) == Some(session) {
                        this.load_audio(cx);
                    }
                }
                UploadEvent::Transcribed(session) => this.transcribed(session.clone(), cx),
            }),
            cx.observe(&summary_jobs, |_, _, cx| cx.notify()),
            cx.subscribe(&summary_jobs, |this, _, event, cx| match event {
                summary::SummaryEvent::AutoFinished { .. } | summary::SummaryEvent::Started(_) => {}
                summary::SummaryEvent::AutoStarted(session) => {
                    if this.session_id() == Some(session) && this.view != Some(NoteTab::Transcript)
                    {
                        this.view = None;
                        cx.notify();
                    }
                }
                summary::SummaryEvent::Completed {
                    session, document, ..
                } => {
                    if this.session_id() == Some(session) {
                        if this
                            .summary_editors
                            .get(document)
                            .is_some_and(|summary| !summary.editor.read(cx).is_dirty())
                        {
                            this.summary_editors.remove(document);
                        }
                        // Clean notes may have renamed the note and moved its revision.
                        this.refresh_session(cx);
                        cx.notify();
                    }
                }
            }),
        ];
        if let Some(live) = LiveState::global(cx) {
            subscriptions.push(cx.observe(&live, |this, _, cx| this.live_changed(cx)));
        }
        let folder_picker = cx.new(|cx| FolderPicker::new(runtime.clone(), cx));
        subscriptions.push(cx.subscribe_in(
            &folder_picker,
            window,
            |this, _, event, window, cx| this.folder_picked(event, window, cx),
        ));
        let pending_edits = cx.new(|cx| super::edit_review::PendingEdits::new(runtime.clone(), cx));
        subscriptions.push(cx.subscribe(
            &pending_edits,
            |_, _, event: &super::edit_review::OpenReview, cx| {
                cx.emit(NoteEvent::OpenReview(event.0.clone()))
            },
        ));
        let templates_cancel = CancellationToken::new();
        resource_list::watch(
            &runtime,
            templates::LIBRARY_SQL,
            templates_cancel.clone(),
            cx,
            |this, rows, cx| {
                if let Ok(rows) = rows {
                    this.templates = Arc::new(templates::decode_library(&rows));
                    cx.notify();
                }
            },
        );
        Self {
            runtime,
            title,
            current: None,
            content: None,
            message: "Select a note from your local library.".into(),
            busy: false,
            loading: false,
            generation: Generation::default(),
            cancellation: CancellationToken::new(),
            rename_pending: false,
            rename_error: false,
            rename_waiters: Vec::new(),
            newer_session: None,
            mode: SessionMode::Inactive,
            audio: None,
            batch: None,
            menu_note_content: false,
            refocus_memo: false,
            transcript_events: Vec::new(),
            transcript_state: (false, false),
            player: None,
            menu: false,
            menu_index: None,
            menu_focus: cx.focus_handle(),
            return_focus: None,
            details: Details::default(),
            view: None,
            summary_editors: HashMap::new(),
            summaries_read_only: false,
            transcript: None,
            details_task: None,
            details_gated: None,
            compact_folder: false,
            model: None,
            picker: None,
            templates: Arc::default(),
            templates_cancel,
            memo_template: None,
            memo_saved: None,
            edited_notes: HashSet::new(),
            folder_picker,
            folder_open: false,
            folder_chip_hovered: false,
            clock: Clock::default(),
            floating_bar_enabled: true,
            pending_transcript_position: None,
            always_on_top: None,
            meeting_info: None,
            export: None,
            tab_menu: None,
            active_tab: Default::default(),
            pending_edits,
            versions: Default::default(),
            standalone: false,
            sidebar_expanded: true,
            starting: None,
            pause_pending: false,
            pause_error: None,
            find: cx.new(FindBar::new),
            brief: None,
            brief_job: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_standalone(&mut self) {
        self.standalone = true;
    }

    pub fn set_sidebar_expanded(&mut self, expanded: bool) {
        self.sidebar_expanded = expanded;
    }

    /// Shows "Starting…" on `session` until its recording is live or its start fails.
    pub fn mark_starting(&mut self, session: SessionId, cx: &mut Context<Self>) {
        self.starting = Some(session);
        self.message.clear();
        cx.notify();
    }

    /// A start failed: its "Starting…" ends even if this view moved to another note, and the
    /// status line says why when this view shows it. `false` when it shows another note.
    pub fn start_failed(
        &mut self,
        session: &SessionId,
        error: &desktop_runtime::ServiceError,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.starting.as_ref() == Some(session) {
            self.starting = None;
        }
        if self.session_id() != Some(session) {
            return false;
        }
        let error = error.to_string();
        self.message = if error.starts_with("Sign in") {
            crate::i18n::t("Sign in to record", cx).into()
        } else {
            error
        };
        cx.notify();
        true
    }

    #[cfg(test)]
    pub(crate) fn start_state(&self) -> (bool, &str) {
        (self.starting.is_some(), &self.message)
    }

    /// Opens the browser to sign in; the status line clears once it is done.
    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(job) = cx
            .try_global::<crate::application_services::PlatformAccount>()
            .map(|account| account.sign_in())
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.message = result
                    .err()
                    .map(|error| error.to_string())
                    .unwrap_or_default();
                cx.notify();
            });
        })
        .detach();
    }

    pub fn has_unsaved_title(&self, cx: &gpui::App) -> bool {
        self.busy
            || self.current.as_ref().is_some_and(|session| {
                self.title.read(cx).buffer.text.as_str() != session.summary.title.as_ref()
            })
    }

    /// Opened, but the first details snapshot has not arrived: the body would flash empty.
    /// A note with no content yet has nothing to wait for, and its memo editor must be there to
    /// take focus.
    fn details_pending(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|session| session.summary.has_content)
            && !self.loading
            && self.details.is_welcome.is_none()
            && self.message.is_empty()
    }

    /// Whether the open note's live recording is paused.
    fn live_paused(&self, cx: &gpui::App) -> bool {
        self.mode == SessionMode::Active
            && self.current.as_ref().is_some_and(|session| {
                LiveState::global(cx).is_some_and(|live| {
                    live.read(cx)
                        .session(&session.summary.id)
                        .is_some_and(|live| live.paused)
                })
            })
    }

    fn toggle_recording_pause(&mut self, cx: &mut Context<Self>) {
        if self.pause_pending {
            return;
        }
        let paused = self.live_paused(cx);
        self.set_recording_paused(!paused, cx);
    }

    fn set_recording_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if self.pause_pending {
            return;
        }
        let Some(services) = cx.try_global::<MeetingServices>().cloned() else {
            return;
        };
        let reply = services.capture.set_paused(paused);
        let pending = reply.is_ok();
        if pending {
            self.pause_pending = true;
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            let result = crate::meeting::host::acknowledged(reply).await;
            let _ = this.update(cx, |this, cx| {
                if pending {
                    this.pause_pending = false;
                }
                if let Err(error) = result {
                    let error = error.to_string();
                    this.message = error.clone();
                    this.pause_error = Some(error);
                } else if this.pause_error.as_deref() == Some(this.message.as_str()) {
                    this.message.clear();
                    this.pause_error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn live_changed(&mut self, cx: &mut Context<Self>) {
        if self
            .starting
            .as_ref()
            .is_some_and(|starting| LiveState::mode(cx, starting) != SessionMode::Inactive)
        {
            self.starting = None;
        }
        let Some(session) = &self.current else {
            return;
        };
        let mode = LiveState::mode(cx, &session.summary.id);
        let ended = mode == SessionMode::Inactive && self.mode != SessionMode::Inactive;
        if mode != self.mode || mode != SessionMode::Inactive {
            self.mode = mode;
            cx.notify();
        }
        if ended {
            // A resumed recording appends to the same file, so the player must reopen it.
            self.player = None;
            self.load_audio(cx);
        }
    }

    fn sync_batch(&mut self, cx: &mut Context<Self>) {
        let batch = self.current.as_ref().and_then(|session| {
            Uploads::global(cx)
                .read(cx)
                .job(&session.summary.id)
                .cloned()
        });
        if batch != self.batch {
            self.batch = batch;
            cx.notify();
        }
    }

    /// Looks for the session's saved recording.
    fn load_audio(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(services)) = (&self.current, cx.try_global::<MeetingServices>())
        else {
            return;
        };
        let id = session.summary.id.clone();
        let Ok(reply) = services.capture.audio_path(id.clone()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let path = reply.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                if this.current.as_ref().map(|session| &session.summary.id) != Some(&id)
                    || this.audio == path
                {
                    return;
                }
                this.audio = path;
                this.player = None;
                if let Some(transcript) = &this.transcript {
                    let audio = this.audio.clone();
                    transcript.update(cx, |transcript, cx| transcript.set_audio(audio, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_content(
        &mut self,
        session_id: &SessionId,
        content: AnyView,
        cx: &mut Context<Self>,
    ) {
        if self
            .current
            .as_ref()
            .is_some_and(|session| &session.summary.id == session_id)
        {
            if let Ok(editor) = content.clone().downcast::<EditorPane>() {
                self.adopt_brief_editor(&editor, cx);
                if let Some(service) = editor.read(cx).attachment_service() {
                    for summary in self.summary_editors.values() {
                        summary.editor.update(cx, |summary, cx| {
                            summary.set_attachment_service(service.clone(), cx)
                        });
                    }
                }
            }
            self.memo_saved = content.clone().downcast::<EditorPane>().ok().map(|editor| {
                let session = session_id.clone();
                cx.subscribe(&editor, move |this, _, event: &EditorEvent, cx| {
                    if let EditorEvent::Saved(snapshot) = event {
                        if session.0.as_ref() != "takeaway-onboarding-demo-v1"
                            && this.details.is_welcome == Some(false)
                            && snapshot_has_content(snapshot)
                            && this.edited_notes.insert(session.clone())
                        {
                            crate::telemetry::track("note_edited", &[("has_content", json!(true))]);
                        }
                        this.memo_saved(&session, cx);
                    }
                })
            });
            self.observe_memo(&content, cx);
            self.content = Some(content);
            if !self.rename_error {
                self.message.clear();
            }
            cx.notify();
        }
    }

    pub fn cancel_open(&mut self) {
        self.cancellation.cancel();
        self.generation.advance();
        self.loading = false;
    }

    pub fn remove_sessions(&mut self, ids: &[SessionId], cx: &mut Context<Self>) {
        let _ = self.cancel_brief(ids, &[], cx);
        if self
            .current
            .as_ref()
            .is_some_and(|session| ids.contains(&session.summary.id))
        {
            self.resolve_rename_waiters(|| Err(desktop_runtime::ServiceError::Cancelled));
            self.cancel_open();
            self.current = None;
            self.reset_details();
            self.content = None;
            self.message.clear();
            self.title
                .update(cx, |title, cx| title.set_text(String::new(), cx));
            cx.notify();
        }
    }

    fn reset_details(&mut self) {
        self.folder_open = false;
        self.meeting_info = None;
        self.export = None;
        self.tab_menu = None;
        self.details = Details::default();
        self.details_task = None;
        self.view = None;
        self.summary_editors.clear();
        self.transcript = None;
        self.transcript_events.clear();
        self.transcript_state = (false, false);
        self.audio = None;
        self.player = None;
        self.picker = None;
        self.versions = Default::default();
        self.brief = None;
    }

    fn restore_title(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.loading {
            return;
        }
        if self.rename_error {
            self.reload_title(cx);
            return;
        }
        if let Some((base, newer)) = self.newer_session.take()
            && self
                .current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &base))
        {
            self.current = Some(newer.clone());
            cx.emit(NoteEvent::TitleUpdated(newer));
        }
        if let Some(session) = &self.current {
            self.title.update(cx, |title, cx| {
                title.set_text(session.summary.title.to_string(), cx)
            });
            self.message.clear();
            self.rename_error = false;
            cx.notify();
        }
    }

    fn reload_title(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.current else {
            return;
        };
        let draft = self.title.read(cx).buffer.text.clone();
        self.cancellation.cancel();
        self.cancellation = CancellationToken::new();
        let generation = self.generation.advance();
        let reply = self
            .runtime
            .open_session(session.summary.id.clone(), self.cancellation.clone());
        self.loading = true;
        self.message = "Loading saved title…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(session) => {
                        if this.title.read(cx).buffer.text == draft {
                            this.title.update(cx, |title, cx| {
                                title.set_text(session.summary.title.to_string(), cx)
                            });
                        }
                        let session = Arc::new(session);
                        this.current = Some(session.clone());
                        this.rename_error = false;
                        this.message.clear();
                        cx.emit(NoteEvent::TitleUpdated(session));
                    }
                    Err(error) => {
                        this.message = format!(
                            "Could not load the saved title: {error}. Your input is preserved."
                        );
                        cx.emit(NoteEvent::RenameFailed);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self.has_unsaved_title(cx) {
            self.message = "Save or restore your title before changing notes.".into();
            cx.notify();
            return;
        }
        if self.has_unsaved_summary(cx) {
            self.message = "Save or restore your summary edits before changing notes.".into();
            cx.notify();
            return;
        }
        self.cancellation.cancel();
        self.cancellation = CancellationToken::new();
        let generation = self.generation.advance();
        let reply = self.runtime.open_session(id, self.cancellation.clone());
        self.loading = true;
        self.message.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(session) => {
                        if this.has_unsaved_title(cx) || this.has_unsaved_summary(cx) {
                            this.message =
                                "The note changed while opening another. Save or restore it first."
                                    .into();
                            cx.emit(NoteEvent::Failed);
                            cx.notify();
                        } else {
                            this.show(session, cx);
                        }
                    }
                    Err(error) => {
                        this.message = error.to_string();
                        cx.emit(NoteEvent::Failed);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn show(&mut self, session: OpenSession, cx: &mut Context<Self>) {
        self.resolve_rename_waiters(|| Err(desktop_runtime::ServiceError::Cancelled));
        self.find.update(cx, |find, cx| find.close(cx));
        self.content = None;
        self.menu = false;
        self.rename_pending = false;
        self.rename_error = false;
        self.reset_details();
        self.details.folder = folder_label(&session.summary.folder_path);
        self.details.folder_path = session.summary.folder_path.clone();
        self.watch_details(session.summary.id.clone(), cx);
        self.reset_versions();
        let session = Arc::new(session);
        cx.emit(NoteEvent::Opened(session.clone()));
        // A note without a memo shows the empty editor; its first edit creates it.
        cx.emit(WorkspaceEvent::OpenEditor {
            session_id: session.summary.id.clone(),
            document: session
                .note
                .clone()
                .unwrap_or_else(|| DocumentSnapshot::unsaved_note(session.summary.id.clone())),
        });
        self.title.update(cx, |title, cx| {
            title.set_text(session.summary.title.to_string(), cx)
        });
        self.message.clear();
        self.mode = LiveState::mode(cx, &session.summary.id);
        let id = session.summary.id.0.clone();
        self.pending_edits
            .update(cx, |banner, cx| banner.set_session(Some(id), cx));
        self.current = Some(session);
        self.hold_title(cx);
        self.sync_batch(cx);
        self.load_audio(cx);
        self.load_model(cx);
        self.load_brief(cx);
        if let Some((session, start_ms)) = self.pending_transcript_position.take()
            && self.session_id() == Some(&session)
        {
            self.apply_transcript_position(session, start_ms, cx);
        }
        cx.notify();
    }

    fn load_model(&mut self, cx: &mut Context<Self>) {
        let Ok(reply) = summary::load_model(&self.runtime) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            if let Ok(model) = reply.receive().await {
                let _ = this.update(cx, |this, cx| {
                    this.model = Some(model);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn watch_details(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.details_task = None;
        self.details_gated = details::gated(&id, cx);
        let reply = self.runtime.watch_query(
            "SELECT s.folder_path, s.event_json, s.metadata_json,
               EXISTS (SELECT 1 FROM transcripts t WHERE t.session_id = s.id AND t.deleted_at IS NULL
                 AND octet_length(t.words_json) > 2
               ) AS has_transcript,
               (SELECT icon_json FROM folders f WHERE f.path = s.folder_path AND f.deleted_at IS NULL
                 LIMIT 1) AS folder_icon,
               (SELECT json_object('body', COALESCE(CASE WHEN s.locked = 0 OR s.id IN (SELECT value FROM json_each(?2)) THEN m.body END, ''), 'body_format', m.body_format)
                FROM session_documents m WHERE m.session_id = s.id AND m.kind = 'note'
                  AND m.deleted_at IS NULL
                ORDER BY m.id = m.session_id DESC, m.created_at, m.id LIMIT 1
               ) AS memo,
               (SELECT json_group_array(json_object(
                  'id', d.id, 'session_id', d.session_id, 'kind', d.kind, 'title', d.title,
                  'template_id', d.template_id, 'body_format', d.body_format, 'body', COALESCE(CASE WHEN s.locked = 0 OR s.id IN (SELECT value FROM json_each(?2)) THEN d.body END, ''),
                  'created_at', d.created_at, 'updated_at', d.updated_at,
                  'generation_metadata_json', d.generation_metadata_json))
                FROM (SELECT * FROM session_documents WHERE session_id = s.id
                  AND kind IN ('summary', 'template_output') AND deleted_at IS NULL
                  ORDER BY sort_order, id) d
               ) AS summaries
             FROM sessions s WHERE s.id = ?1 AND s.deleted_at IS NULL"
                .into(),
            vec![json!(id), crate::meeting::access::param()],
        );
        self.details_task = Some(cx.spawn(async move |this, cx| {
            let result = async { reply?.receive().await }.await;
            let mut watch = match result {
                Ok(watch) => watch,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.message = format!("Note details unavailable: {error}");
                        cx.notify();
                    });
                    return;
                }
            };
            loop {
                let rows = watch.snapshots.borrow_and_update().rows.clone();
                let error = watch
                    .terminal_error()
                    .or_else(|| watch.errors.try_recv().ok());
                let terminal = error.is_some();
                if this
                    .update(cx, |this, cx| {
                        if !this
                            .current
                            .as_ref()
                            .is_some_and(|session| session.summary.id == id)
                        {
                            return;
                        }
                        if let Some(error) = error {
                            this.message = format!("Note details unavailable: {error}");
                        } else if let Some(row) = rows.first() {
                            this.apply_details(row);
                        } else {
                            // No row yet still ends the wait for details.
                            this.details.is_welcome.get_or_insert(false);
                        }
                        cx.notify();
                    })
                    .is_err()
                    || terminal
                    || watch.snapshots.changed().await.is_err()
                {
                    break;
                }
            }
            let _ = watch.unsubscribe().await;
        }));
    }

    fn tabs(&self) -> Vec<NoteTab> {
        let Some(session) = &self.current else {
            return Vec::new();
        };
        let ids: Vec<Arc<str>> = self
            .details
            .summaries
            .iter()
            .map(|summary| summary.id.0.clone())
            .collect();
        let inactive = self.mode == SessionMode::Inactive;
        let ids = if ids.is_empty() && self.details.has_transcript && inactive {
            summary_ids(&[], &session.summary.id, true)
        } else {
            ids
        };
        // Shows the transcript, plus keeping the tab reachable when conflicted or
        // unsaved transcript drafts remain after the underlying transcript was cleared.
        let transcript = self.details.has_transcript
            || self.audio.is_some()
            || !inactive
            || self.batch.is_some()
            || self.transcript_state.0;
        note_tabs(&ids, transcript)
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.current.as_ref().map(|session| &session.summary.id)
    }

    /// The line for this note while its recording isn't all transcribed, and what it offers.
    fn waiting_to_transcribe(&self, cx: &gpui::App) -> Option<(Option<Offer>, &'static str)> {
        self.session_id()
            .filter(|_| self.mode == SessionMode::Inactive)
            .and_then(|session| retry::banner(session, self.details.has_transcript, cx))
    }

    /// What `waiting_to_transcribe` says, under the note.
    fn waiting_line(&self, colors: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (offer, note) = self
            .waiting_to_transcribe(cx)
            .filter(|_| self.message.is_empty())?;
        let text = crate::i18n::t(note, cx);
        let action = offer.map(|offer| {
            let (id, label) = match offer {
                Offer::SignIn => ("sign-in-to-transcribe", "Sign in"),
                Offer::TryAgain => ("finish-transcript", "Try again"),
            };
            let label = crate::i18n::t_resolved(label, cx);
            div()
                .id(id)
                .a11y_button(label.text)
                .a11y_language(label.locale)
                .cursor_pointer()
                .text_color(colors.foreground)
                .child(label.text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    match (offer, this.session_id().cloned()) {
                        (Offer::SignIn, _) => this.sign_in(cx),
                        (Offer::TryAgain, Some(session)) => retry::retry_now(&session, cx),
                        (Offer::TryAgain, None) => {}
                    }
                }))
        });
        Some(
            div()
                .id("note-waiting")
                .a11y_status(text, false)
                .px_3()
                .py_1()
                .flex()
                .gap_3()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child(text)
                .children(action),
        )
    }

    /// The shown note's memo and summary editors.
    fn editors(&self) -> Vec<Entity<EditorPane>> {
        self.content
            .clone()
            .and_then(|content| content.downcast::<EditorPane>().ok())
            .into_iter()
            .chain(
                self.summary_editors
                    .values()
                    .map(|summary| summary.editor.clone()),
            )
            .collect()
    }

    fn resolve_rename_waiters(&mut self, result: impl Fn() -> desktop_runtime::Result<()>) {
        for waiter in self.rename_waiters.drain(..) {
            let _ = waiter.send(result());
        }
    }

    #[cfg(test)]
    pub(super) fn edit_title_draft(&mut self, title: String, cx: &mut Context<Self>) {
        self.title.update(cx, |input, cx| input.set_text(title, cx));
    }

    #[cfg(test)]
    pub(super) fn open_summary_editor_for_test(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditorPane>> {
        if let Some(summary) = self.summary_editors.get(&DocumentId(id.into())) {
            return Some(summary.editor.clone());
        }
        let session = self.current.as_ref()?.clone();
        let document = self
            .details
            .summaries
            .iter()
            .find(|summary| summary.id.0.as_ref() == id)?
            .clone();
        Some(self.open_summary_editor(
            &session.summary.id,
            document,
            session.summary.title.to_string(),
            window,
            cx,
        ))
    }

    #[cfg(test)]
    pub(super) fn memo_editor_for_test(&self) -> Option<Entity<EditorPane>> {
        self.memo_editor()
    }

    pub fn dirty_memo(&self, cx: &gpui::App) -> Option<(SessionId, Entity<EditorPane>)> {
        self.session_id().cloned().zip(
            self.memo_editor()
                .filter(|editor| editor.read(cx).is_dirty()),
        )
    }

    /// When the shown note is one of `ids`, starts saving its title and unsaved editor drafts,
    /// so they land before a deletion's tombstone, which rejects later saves.
    pub fn flush_drafts(
        &mut self,
        ids: &[SessionId],
        dirty_memos: &[(SessionId, Entity<EditorPane>)],
        cx: &mut Context<Self>,
    ) -> Vec<Flush> {
        let mut flushes = Vec::new();
        if let Some(flush) = self.cancel_brief(ids, dirty_memos, cx) {
            flushes.push(flush);
        }
        if !self.session_id().is_some_and(|id| ids.contains(id)) {
            return flushes;
        }
        self.rename(cx);
        if self.busy {
            let (tx, rx) = futures::channel::oneshot::channel();
            self.rename_waiters.push(tx);
            flushes.push(rx);
        }
        flushes.extend(self.editors().into_iter().filter_map(|editor| {
            editor.update(cx, |editor, _| editor.is_dirty().then(|| editor.flush()))
        }));
        if let Some(transcript) = &self.transcript {
            flushes.extend(transcript.update(cx, |transcript, cx| transcript.flush(false, cx)));
        }
        flushes
    }

    fn apply_saved_summary_headings(&mut self, allow_held: bool, cx: &mut Context<Self>) {
        if !allow_held && self.session_id().is_some_and(|id| NoteHolds::held(cx, id)) {
            return;
        }
        let mut next_title = None;
        for summary in self.summary_editors.values_mut() {
            let Some((save_seq, snapshot)) = summary.editor.read(cx).saved_snapshot() else {
                continue;
            };
            if save_seq <= summary.applied_save_seq {
                continue;
            }
            summary.applied_save_seq = save_seq;
            let heading = first_line_title(&snapshot.body);
            if summary.heading != heading {
                summary.heading = heading.clone();
                if let Some(title) = heading {
                    next_title = Some(title);
                }
            }
        }
        if let Some(title) = next_title
            && self
                .current
                .as_ref()
                .is_some_and(|session| session.summary.title.as_ref() != title)
        {
            self.title.update(cx, |input, cx| input.set_text(title, cx));
            self.rename(cx);
        }
    }

    /// Starts any note rename implied by saved summary headings before tombstoning.
    pub fn flush_summary_renames(
        &mut self,
        ids: &[SessionId],
        cx: &mut Context<Self>,
    ) -> Vec<Flush> {
        if !self.session_id().is_some_and(|id| ids.contains(id)) {
            return Vec::new();
        }
        self.apply_saved_summary_headings(true, cx);
        if self.busy {
            let (tx, rx) = futures::channel::oneshot::channel();
            self.rename_waiters.push(tx);
            vec![rx]
        } else {
            Vec::new()
        }
    }

    /// The title, like the editors, takes no edits while paused/closing or while a deletion holds
    /// the shown note.
    fn hold_title(&mut self, cx: &mut Context<Self>) {
        let deletion_held = self.session_id().is_some_and(|id| NoteHolds::held(cx, id));
        self.title.update(cx, |title, cx| {
            title.set_read_only(deletion_held || self.summaries_read_only, cx)
        });
        if let Some(id) = self
            .brief_job
            .as_ref()
            .map(|job| job.session.clone())
            .filter(|id| NoteHolds::held(cx, id))
        {
            let _ = self.cancel_brief(std::slice::from_ref(&id), &[], cx);
        }
        if !deletion_held {
            self.apply_saved_summary_headings(false, cx);
        }
    }

    /// The summary the note shows, which chat edits and corrections target by default.
    pub fn shown_summary(&self) -> Option<Arc<str>> {
        self.current.as_ref()?;
        let tabs = self.tabs();
        match current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs) {
            NoteTab::Summary(id) => Some(id),
            _ => None,
        }
    }

    /// The shown view is a summary with content.
    pub fn editable_summary_shown(&self) -> bool {
        let Some(session) = &self.current else {
            return false;
        };
        let tabs = self.tabs();
        let NoteTab::Summary(id) =
            current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs)
        else {
            return false;
        };
        self.details
            .summaries
            .iter()
            .find(|summary| summary.id.0 == id)
            .is_some_and(|summary| summary_has_content(&summary.body, &session.summary.title))
    }

    fn meeting_over(&self) -> bool {
        self.mode != SessionMode::Active
            && (self.details.event_ended || self.details.has_transcript || self.audio.is_some())
    }

    pub(crate) fn rename(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            self.rename_pending = true;
            return;
        }
        if self.loading {
            return;
        }
        let Some(session) = &self.current else {
            return;
        };
        let title: Arc<str> = self.title.read(cx).buffer.text.as_str().into();
        if title == session.summary.title {
            return;
        }
        let reply = self.runtime.rename_session(RenameSession {
            base: session.summary.clone(),
            title: title.clone(),
        });
        self.busy = true;
        self.rename_error = false;
        self.message.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(session) => {
                        this.current = Some(Arc::new(session));
                        cx.emit(NoteEvent::TitleUpdated(
                            this.current.as_ref().unwrap().clone(),
                        ));
                        this.message.clear();
                        if std::mem::take(&mut this.rename_pending) {
                            this.rename(cx);
                        }
                        if !this.busy {
                            this.resolve_rename_waiters(|| Ok(()));
                        }
                    }
                    Err(error) => {
                        this.rename_pending = false;
                        this.rename_error = true;
                        this.message =
                            format!("Title not saved: {error}. Your input is preserved.");
                        cx.emit(NoteEvent::RenameFailed);
                        let reason: Arc<str> = error.to_string().into();
                        this.resolve_rename_waiters(|| {
                            Err(desktop_runtime::ServiceError::Failed(reason.clone()))
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The overflow menu, group by group. Other note actions add rows to their group.
    fn menu_items(&self, cx: &gpui::App) -> Vec<MenuItem> {
        use MenuAction::*;
        let live = self.mode != SessionMode::Inactive;
        let (listen_icon, listen_label) = if live {
            (
                "editor/MicOff01Icon.svg",
                crate::i18n::t("Stop listening", cx),
            )
        } else if self.details.has_transcript || self.audio.is_some() {
            ("editor/Mic01Icon.svg", "Resume recording")
        } else {
            ("editor/Mic01Icon.svg", "Start recording")
        };
        let mut always_on_top = MenuItem::new(
            AlwaysOnTop,
            "editor/PinIcon.svg",
            crate::i18n::t("Always on top", cx),
        )
        .disabled(self.always_on_top.is_none());
        always_on_top.checked = self.always_on_top == Some(true);
        menu_rows(vec![
            vec![
                MenuItem::new(
                    MeetingInfo,
                    "editor/Calendar04Icon.svg",
                    crate::i18n::t("Meeting info", cx),
                ),
                MenuItem::new(
                    VersionHistory,
                    "editor/HistoryIcon.svg",
                    crate::i18n::t("Version history", cx),
                ),
            ],
            // The recording rows follow Listen in its group.
            std::iter::once(
                MenuItem::new(Listen, listen_icon, listen_label)
                    .disabled(self.mode == SessionMode::Finalizing),
            )
            .chain(self.recording_menu_items(cx))
            .collect(),
            vec![MenuItem::new(
                Export,
                "editor/FileDownloadIcon.svg",
                crate::i18n::t("Export", cx),
            )],
            [
                // A standalone note window has no "Open in new window".
                (!self.standalone).then(|| {
                    MenuItem::new(
                        OpenWindow,
                        "editor/AppWindowIcon.svg",
                        crate::i18n::t("Open in new window", cx),
                    )
                }),
                (self.floating_bar_enabled && self.mode == SessionMode::Active).then(|| {
                    MenuItem::new(
                        FloatingPanel,
                        "chat/PictureInPictureIcon.svg",
                        crate::i18n::t("Open the recording bar", cx),
                    )
                }),
                Some(always_on_top),
            ]
            .into_iter()
            .flatten()
            .collect(),
            // Lock Note shares Delete's group.
            self.details
                .lock_row
                .map(|(icon, label, disabled)| MenuItem::new(Lock, icon, label).disabled(disabled))
                .into_iter()
                .chain([MenuItem::new(
                    Delete,
                    "editor/TrashIcon.svg",
                    crate::i18n::t("Delete", cx),
                )])
                .collect(),
        ])
    }

    pub fn set_clock(&mut self, clock: Clock, cx: &mut Context<Self>) {
        self.clock = clock;
        if let Some((info, _)) = &self.meeting_info {
            info.update(cx, |info, cx| info.set_clock(clock, cx));
        }
    }

    pub fn set_floating_bar_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.floating_bar_enabled != enabled {
            self.floating_bar_enabled = enabled;
            cx.notify();
        }
    }

    /// Remembers a transcript jump until the cited note has opened and shown its transcript.
    pub fn request_transcript_position(&mut self, session: SessionId, start_ms: i64) {
        self.pending_transcript_position = Some((session, start_ms));
    }

    /// Shows the Transcript tab at a timestamp and plays from there when audio is available.
    pub fn apply_transcript_position(
        &mut self,
        session: SessionId,
        start_ms: i64,
        cx: &mut Context<Self>,
    ) {
        if self.session_id() != Some(&session) {
            self.pending_transcript_position = Some((session, start_ms));
            return;
        }
        self.pending_transcript_position = None;
        self.view = Some(NoteTab::Transcript);
        let transcript = self.ensure_transcript(session, cx);
        transcript.update(cx, |view, cx| view.reveal_at(start_ms, cx));
        cx.notify();
    }

    /// Steps to the previous or next of Summary, Memos and Transcript (⌘⌥←/→), wrapping.
    pub fn step_view(&mut self, forward: bool, cx: &mut Context<Self>) {
        let tabs = self.tabs();
        let current = current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs);
        if let Some(tab) = adjacent_tab(&tabs, &current, forward) {
            self.picker = None;
            self.select_tab(tab, cx);
        }
    }

    fn open_meeting_info(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.current.as_ref().map(|s| s.summary.id.clone()) else {
            return;
        };
        if self.meeting_info.is_some() {
            return;
        }
        let runtime = self.runtime.clone();
        let clock = self.clock;
        let info = cx.new(|cx| MeetingInfo::new(runtime, session, clock, cx));
        let subscription = cx.subscribe(&info, |this, _, event, cx| match event {
            MeetingInfoEvent::OpenTemplates => {
                this.menu = false;
                this.meeting_info = None;
                cx.emit(NoteEvent::OpenTemplates);
                cx.notify();
            }
            MeetingInfoEvent::DateChanged => this.refresh_session(cx),
        });
        self.meeting_info = Some((info, subscription));
        cx.notify();
    }

    /// Takes the stored session after a write that moved its revision, so the next rename's
    /// conditional update does not report a conflict.
    fn refresh_session(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.session_id().cloned() else {
            return;
        };
        let reply = self
            .runtime
            .open_session(id.clone(), CancellationToken::new());
        cx.spawn(async move |this, cx| {
            let Ok(session) = async { reply?.receive().await }.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // A rename in flight brings its own session back.
                if this.busy || this.session_id() != Some(&id) {
                    return;
                }
                let previous = this.current.as_ref().map(|s| s.summary.title.clone());
                let stored = session.summary.title.clone();
                if previous.as_ref() != Some(&stored) {
                    // Another window renamed the note. A draft keeps the old base, so saving it
                    // reports the conflict instead of overwriting the new title; discarding it
                    // shows the new title.
                    let input = this.title.read(cx).buffer.text.clone();
                    if input != *stored {
                        if previous.as_deref() != Some(input.as_str()) {
                            this.newer_session =
                                this.current.clone().map(|base| (base, Arc::new(session)));
                            return;
                        }
                        this.title
                            .update(cx, |title, cx| title.set_text(stored.to_string(), cx));
                    }
                    let session = Arc::new(session);
                    this.current = Some(session.clone());
                    cx.emit(NoteEvent::TitleUpdated(session));
                } else {
                    this.current = Some(Arc::new(session));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_always_on_top(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(previous) = self.always_on_top else {
            return;
        };
        let levels = crate::platform::window_level::window_level(cx);
        match levels.set_always_on_top(window, !previous) {
            Ok(()) => self.always_on_top = Some(!previous),
            Err(error) => tracing::warn!(%error, "always on top failed"),
        }
        cx.notify();
    }

    fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.current.clone() else {
            return;
        };
        let tabs = self.tabs();
        let summary = match current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs)
        {
            NoteTab::Summary(id)
                if self
                    .details
                    .summaries
                    .iter()
                    .any(|summary| summary.id.0 == id) =>
            {
                Some(DocumentId(id))
            }
            _ => None,
        };
        let runtime = self.runtime.clone();
        let editors = self
            .editors()
            .iter()
            .map(|editor| editor.downgrade())
            .collect();
        let modal = cx.new(|cx| {
            ExportModal::new(
                runtime,
                session.summary.id.clone(),
                session.summary.title.clone(),
                summary,
                editors,
                window,
                cx,
            )
        });
        let subscription = cx.subscribe_in(&modal, window, |this, _, event, window, cx| {
            let ExportEvent::Close = event;
            this.export = None;
            if let Some(focus) = this.return_focus.take() {
                focus.focus(window, cx);
            }
            cx.notify();
        });
        self.export = Some((modal, subscription));
        cx.notify();
    }

    fn folder_picked(
        &mut self,
        event: &FolderPickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.folder_open = false;
        match event {
            FolderPickerEvent::Choose { path, create } => {
                if let Some(session) = &self.current {
                    cx.emit(NoteEvent::Request(OpenNote::Move {
                        ids: vec![session.summary.id.clone()].into(),
                        folder: path.clone(),
                        create: *create,
                    }));
                }
            }
            FolderPickerEvent::SeeAll => {
                let path = self.details.folder_path.clone();
                cx.emit(NoteEvent::Open(if path.is_empty() {
                    Route::Folders
                } else {
                    Route::Folder(path)
                }));
            }
            FolderPickerEvent::Dismiss => {}
        }
        if let Some(focus) = self.return_focus.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn tab_menu_items(&self, menu: &TabMenu, cx: &gpui::App) -> Vec<(&'static str, bool, bool)> {
        match menu {
            TabMenu::Memo => {
                let (body, format) = &self.details.memo;
                vec![("Copy", stored_markdown(body, format).is_empty(), false)]
            }
            TabMenu::Summary(id) => {
                let generating = self
                    .current
                    .as_ref()
                    .zip(summary::SummaryJobs::try_global(cx))
                    .is_some_and(|(session, jobs)| {
                        jobs.read(cx)
                            .job(&session.summary.id)
                            .is_some_and(|job| job.shows(id) && job.running())
                    });
                let blocked = generating || self.waits_offline(cx);
                let empty = self
                    .details
                    .summaries
                    .iter()
                    .find(|summary| &summary.id.0 == id)
                    .is_none_or(|summary| {
                        stored_markdown(&summary.body, &summary.body_format).is_empty()
                    });
                let primary = self.tabs().into_iter().find_map(|tab| match tab {
                    NoteTab::Summary(id) => Some(id),
                    _ => None,
                });
                let mut items = vec![("Copy", empty, false), ("Regenerate", blocked, false)];
                if primary.as_ref() != Some(id) {
                    items.push(("Remove", generating, true));
                }
                items
            }
        }
    }

    fn choose_tab_menu(&mut self, menu: TabMenu, label: &str, cx: &mut Context<Self>) {
        self.tab_menu = None;
        match (menu, label) {
            (TabMenu::Memo, "Copy") => {
                let (body, format) = &self.details.memo;
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(stored_markdown(
                    body, format,
                )));
                toasts::success("Memo copied to clipboard", cx);
            }
            (TabMenu::Summary(id), "Copy") => {
                if let Some(summary) = self.details.summaries.iter().find(|s| s.id.0 == id) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(stored_markdown(
                        &summary.body,
                        &summary.body_format,
                    )));
                    let title = self.summary_title(&id, cx);
                    toasts::success(format!("{title} copied to clipboard"), cx);
                }
            }
            (TabMenu::Summary(_), "Regenerate") => self.regenerate(cx),
            (TabMenu::Summary(id), "Remove") => self.remove_summary(id, cx),
            _ => {}
        }
        cx.notify();
    }

    fn summary_template(&self, template_id: &str) -> Option<&Template> {
        self.templates
            .templates
            .iter()
            .find(|template| &*template.id == template_id && !template_id.is_empty())
    }

    /// The template's title, else the stored title.
    fn summary_title(&self, id: &str, cx: &gpui::App) -> SharedString {
        let (raw, template_id) = self
            .details
            .summary_meta
            .get(id)
            .cloned()
            .unwrap_or_default();
        summary::tab_title_for_locale(
            &raw,
            self.summary_template(&template_id),
            &template_id,
            crate::i18n::current_locale(cx),
        )
    }

    /// Removes a summary; the removed tab hands over to the one before it.
    fn remove_summary(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        let tabs = self.tabs();
        let current = current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs);
        if current == NoteTab::Summary(id.clone())
            && let Some(index) = tabs.iter().position(|tab| *tab == current)
            && index > 0
        {
            self.view = Some(tabs[index - 1].clone());
        }
        let reply = self.runtime.submit(move |services| async move {
            let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            services
                .executor
                .execute(
                    "UPDATE session_documents SET deleted_at = ?, updated_at = ? WHERE id = ?
                     AND kind IN ('summary', 'template_output') AND deleted_at IS NULL"
                        .into(),
                    vec![json!(now), json!(now), json!(id)],
                )
                .await
                .map_err(super::mutations::failure)?;
            Ok(())
        });
        cx.spawn(async move |this, cx| {
            if let Err(error) = async { reply?.receive().await }.await {
                let _ = this.update(cx, |this, cx| {
                    this.message = format!("Could not remove the summary: {error}");
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// The overflow recording rows: Re-transcribe saved audio, upload into an empty
    /// note, and reveal the audio folder.
    fn recording_menu_items(&self, cx: &gpui::App) -> Vec<MenuItem> {
        let row = MenuItem::new;
        let running = matches!(self.batch, Some(Job::Running { .. }));
        let inactive = self.mode == SessionMode::Inactive && !running;
        let mut items = Vec::new();
        if (self.audio.is_some() || self.waiting_to_transcribe(cx).is_some()) && inactive {
            items.push(row(
                MenuAction::Retranscribe,
                "editor/RefreshIcon.svg",
                crate::i18n::t("Re-transcribe", cx),
            ));
        }
        if self.audio.is_none()
            && !self.details.has_transcript
            && !self.menu_note_content
            && self.mode == SessionMode::Inactive
        {
            items.push(row(
                MenuAction::UploadAudio,
                "editor/AudioWaveformIcon.svg",
                crate::i18n::t("Upload audio", cx),
            ));
            items.push(row(
                MenuAction::UploadTranscript,
                "editor/FileTextIcon.svg",
                crate::i18n::t("Upload transcript", cx),
            ));
        }
        if self.audio.is_some() {
            items.push(row(
                MenuAction::ShowAudio,
                "meeting/FolderOpenIcon.svg",
                if cfg!(target_os = "macos") {
                    crate::i18n::t("Show audio in Finder", cx)
                } else if cfg!(target_os = "windows") {
                    crate::i18n::t("Show audio in Explorer", cx)
                } else {
                    crate::i18n::t("Show audio in folder", cx)
                },
            ));
        }
        items
    }

    fn current_note_has_content(&self, cx: &gpui::App) -> bool {
        let tabs = self.tabs();
        match current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs) {
            NoteTab::Summary(_) => self.editable_summary_shown(),
            NoteTab::CleanCopy | NoteTab::Transcript => self.details.has_transcript,
            NoteTab::Memos => self
                .memo_editor()
                .is_some_and(|editor| !editor.read(cx).is_pristine()),
        }
    }

    fn step_menu(&mut self, forward: bool, cx: &gpui::App) {
        let items = self.menu_items(cx);
        let enabled: Vec<usize> = (0..items.len())
            .filter(|index| !items[*index].disabled)
            .collect();
        let position = self
            .menu_index
            .and_then(|index| enabled.iter().position(|candidate| *candidate == index));
        self.menu_index = match position {
            Some(position) if forward => enabled.get((position + 1) % enabled.len()).copied(),
            Some(position) => enabled
                .get((position + enabled.len() - 1) % enabled.len())
                .copied(),
            None if forward => enabled.first().copied(),
            None => enabled.last().copied(),
        };
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = false;
        // Participants edited in Meeting info decide whether a brief is offered.
        if self.meeting_info.take().is_some() {
            self.load_brief(cx);
        }
        if self.menu_focus.is_focused(window)
            && let Some(focus) = self.return_focus.take()
        {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn choose_menu(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        // Meeting info opens its submenu, and Always on Top toggles in place.
        match action {
            MenuAction::MeetingInfo => return self.open_meeting_info(cx),
            MenuAction::AlwaysOnTop => return self.toggle_always_on_top(window, cx),
            _ => {}
        }
        let keep_focus = action == MenuAction::Export;
        let return_focus = keep_focus.then(|| self.return_focus.clone()).flatten();
        self.close_menu(window, cx);
        if keep_focus {
            self.return_focus = return_focus;
        }
        let Some(session) = &self.current else {
            return;
        };
        let id = session.summary.id.clone();
        match action {
            MenuAction::Listen => self.toggle_recording(cx),
            MenuAction::Retranscribe => {
                let runtime = self.runtime.clone();
                Uploads::global(cx)
                    .update(cx, |uploads, cx| uploads.retranscribe(&runtime, id, cx));
            }
            MenuAction::UploadAudio => {
                let runtime = self.runtime.clone();
                Uploads::global(cx)
                    .update(cx, |uploads, cx| uploads.upload_audio(&runtime, id, cx));
            }
            MenuAction::UploadTranscript => {
                let runtime = self.runtime.clone();
                Uploads::global(cx).update(cx, |uploads, cx| {
                    uploads.upload_transcript(&runtime, id, cx)
                });
            }
            MenuAction::ShowAudio => {
                Uploads::global(cx).update(cx, |uploads, cx| uploads.show_audio(id, cx));
            }
            MenuAction::Export => self.open_export(window, cx),
            MenuAction::OpenWindow => cx.emit(NoteEvent::Request(OpenNote::Window(id))),
            MenuAction::FloatingPanel => cx.emit(NoteEvent::OpenFloatingPanel),
            MenuAction::VersionHistory => self.open_history(window, cx),
            MenuAction::Delete => cx.emit(NoteEvent::Request(OpenNote::Delete(vec![id].into()))),
            MenuAction::Lock => super::note_lock::toggle_from_menu(id, cx),
            MenuAction::MeetingInfo | MenuAction::AlwaysOnTop => {}
        }
    }

    fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        // A second press while this note's start gets ready would only be refused as busy.
        let getting_ready = cx.try_global::<MeetingServices>().is_some_and(|services| {
            let update = services.capture.take_update();
            update.phase == crate::meeting::capture::Phase::Loading
                && update.session.as_ref() == self.session_id()
        });
        if getting_ready && self.starting.as_ref() == self.session_id() {
            return;
        }
        if let Some(id) = self
            .session_id()
            .filter(|_| self.mode == SessionMode::Inactive)
        {
            self.mark_starting(id.clone(), cx);
        }
        if let Some(session) = &self.current {
            cx.emit(WorkspaceEvent::Meeting(
                if self.mode != SessionMode::Inactive {
                    MeetingIntent::Stop
                } else {
                    MeetingIntent::Start {
                        session_id: session.summary.id.clone(),
                    }
                },
            ));
        }
    }

    fn select_tab(&mut self, tab: NoteTab, cx: &mut Context<Self>) {
        if self.view.as_ref() != Some(&tab) {
            self.find.update(cx, |find, cx| find.close(cx));
        }
        self.view = Some(tab);
        cx.notify();
    }

    fn searchable(&self) -> bool {
        let tab = current_tab(
            self.view.as_ref(),
            self.mode == SessionMode::Active,
            &self.tabs(),
        );
        self.current.is_some() && self.find_target(&tab).is_some()
    }

    /// The note search keys: ⌘F toggles the find bar
    /// and ⌘H opens it with replace. Returns whether the note took the key; a taken ⌘H never
    /// reaches the app menu's Hide.
    pub(crate) fn find_shortcut(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = event.keystroke.modifiers;
        let replace = match event.keystroke.key.as_str() {
            "f" => false,
            "h" => true,
            _ => return false,
        };
        if !modifiers.secondary(cx) || modifiers.shift || modifiers.alt || !self.searchable() {
            return false;
        }
        self.find.update(cx, |find, cx| {
            if replace {
                find.toggle_replace(window, cx)
            } else {
                find.toggle(window, cx)
            }
        });
        true
    }

    /// What the find bar searches on `tab`, and whether it may replace there.
    fn find_target(&self, tab: &NoteTab) -> Option<(FindTarget, bool)> {
        match tab {
            NoteTab::Summary(id) => self
                .summary_editors
                .get(&DocumentId(id.clone()))
                .map(|summary| (FindTarget::Editor(summary.editor.downgrade()), true)),
            NoteTab::Memos => self
                .content
                .clone()
                .and_then(|content| content.downcast::<EditorPane>().ok())
                .map(|editor| (FindTarget::Editor(editor.downgrade()), true)),
            NoteTab::Transcript => self
                .transcript
                .as_ref()
                .filter(|_| self.current.is_some())
                .map(|view| (FindTarget::Transcript(view.downgrade()), false)),
            NoteTab::CleanCopy => None,
        }
    }

    fn summary_view(
        &mut self,
        id: &Arc<str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let session = self.current.clone()?;
        let colors = theme(window);
        let document = self
            .details
            .summaries
            .iter()
            .find(|summary| &summary.id.0 == id)
            .cloned();
        let has_content = document.as_ref().is_some_and(|document| {
            if document.body_format.as_ref() == "markdown" {
                !document.body.trim().is_empty()
            } else {
                first_line_title(&document.body).is_some()
            }
        });
        let title = session.summary.title.to_string();
        if let Some(state) = self.summary_state(
            document.as_ref().map(|document| &document.id),
            has_content,
            &title,
            colors,
            cx,
        ) {
            return Some(state);
        }
        let document = document?;
        // A clean editor opened before a generated revision landed reopens on it.
        let editor = match self.summary_editors.get(&document.id) {
            Some(summary)
                if summary.editor.read(cx).is_dirty()
                    || summary.editor.read(cx).init.document.updated_at >= document.updated_at =>
            {
                summary.editor.clone()
            }
            _ => self.open_summary_editor(&session.summary.id, document, title, window, cx),
        };
        Some(
            div()
                .debug_selector(|| "summary-editor".into())
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(editor)
                .into_any_element(),
        )
    }

    fn open_summary_editor(
        &mut self,
        session_id: &SessionId,
        document: DocumentSnapshot,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorPane> {
        let init = EditorInit {
            session_id: session_id.clone(),
            document: document.clone(),
            return_focus: self.title.focus_handle(cx),
        };
        let runtime = self.runtime.clone();
        // The memo's session-scoped attachments, so previews, drops and pasted images work.
        let attachments = self
            .memo()
            .and_then(|memo| memo.read(cx).attachment_service());
        let read_only = self.summaries_read_only;
        // The summary editor leads with the note title and shows no other placeholder.
        let editor = cx.new(|cx| {
            let mut editor = EditorPane::titled(
                LaneContext { runtime },
                init,
                title.clone().into(),
                window,
                cx,
            );
            editor.set_placeholder(None);
            if read_only {
                editor.set_read_only(true, cx);
            }
            if let Some(service) = attachments {
                editor.set_attachment_service(service, cx);
            }
            editor
        });
        let id = document.id.clone();
        let subscriptions = [
            cx.subscribe(&editor, {
                let id = id.clone();
                move |this, _, event: &EditorEvent, cx| this.summary_event(&id, event, cx)
            }),
            cx.subscribe(&editor, |_, _, request: &EditorRequest, cx| {
                cx.emit(request.clone())
            }),
            cx.observe(&editor, {
                let id = id.clone();
                move |this, editor, cx| {
                    let conflict = editor.read(cx).save_conflict();
                    if let Some(summary) = this.summary_editors.get_mut(&id)
                        && summary.conflict != conflict
                    {
                        summary.conflict = conflict;
                        cx.notify();
                    }
                }
            }),
        ];
        // The editor shows the note title as its first line whenever the note has one.
        let heading = match title.trim() {
            "" => first_line_title(&document.body),
            title => Some(title.to_owned()),
        };
        self.summary_editors.insert(
            id,
            SummaryEditor {
                editor: editor.clone(),
                heading,
                applied_save_seq: 0,
                conflict: false,
                _subscriptions: subscriptions,
            },
        );
        editor
    }

    fn summary_event(&mut self, _id: &DocumentId, event: &EditorEvent, cx: &mut Context<Self>) {
        match event {
            // The app renames the note from the summary's first line when it is edited.
            EditorEvent::Saved(_) => {
                self.apply_saved_summary_headings(false, cx);
                cx.notify();
            }
            EditorEvent::Dirty { .. } | EditorEvent::SaveFailed { .. } => cx.notify(),
            event => cx.emit(event.clone()),
        }
    }

    /// A summary editor's edits that are not saved yet, which keep the note open.
    pub fn has_unsaved_summary(&self, cx: &gpui::App) -> bool {
        self.summary_editors
            .values()
            .any(|summary| summary.editor.read(cx).is_dirty())
    }

    /// Saves the summary editors' edits, as quitting and closing a window do the memo's;
    /// `read_only` holds the editors until `resume_summaries`.
    pub fn flush_summaries(&mut self, read_only: bool, cx: &mut Context<Self>) -> Vec<Flush> {
        if read_only {
            self.summaries_read_only = true;
            self.hold_title(cx);
        }
        self.summary_editors
            .values()
            .filter_map(|summary| {
                summary.editor.update(cx, |editor, cx| {
                    if read_only {
                        editor.set_read_only(true, cx);
                    }
                    editor.is_dirty().then(|| editor.flush())
                })
            })
            .collect()
    }

    /// Flushes unsaved transcript edits and in-flight speaker splits before closing or pausing.
    pub fn flush_transcript(&mut self, read_only: bool, cx: &mut Context<Self>) -> Vec<Flush> {
        let Some(transcript) = &self.transcript else {
            return Vec::new();
        };
        transcript.update(cx, |transcript, cx| transcript.flush(read_only, cx))
    }

    /// Surfaces any conflicted or unsaved transcript draft by switching to the Transcript tab
    /// and ensuring its recovery controls are visible.
    pub fn reveal_transcript_conflict(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(transcript) = self.transcript.clone() else {
            return false;
        };
        let revealed =
            transcript.update(cx, |transcript, cx| transcript.reveal_conflicted_draft(cx));
        if revealed {
            self.transcript_state = (true, transcript.read(cx).edit_mode());
            self.select_tab(NoteTab::Transcript, cx);
        }
        revealed
    }

    pub fn resume_summaries(&mut self, cx: &mut Context<Self>) {
        self.summaries_read_only = false;
        self.hold_title(cx);
        for summary in self.summary_editors.values() {
            summary
                .editor
                .update(cx, |editor, cx| editor.set_read_only(false, cx));
        }
        if let Some(transcript) = &self.transcript {
            transcript.update(cx, |transcript, cx| transcript.set_read_only(false, cx));
        }
    }

    #[cfg(test)]
    pub(crate) fn transcript(&self) -> Option<Entity<TranscriptView>> {
        self.transcript.clone()
    }

    #[cfg(test)]
    pub(crate) fn select_transcript_tab(&mut self, cx: &mut Context<Self>) {
        self.select_tab(NoteTab::Transcript, cx);
    }

    #[cfg(test)]
    pub(crate) fn select_memos_tab(&mut self, cx: &mut Context<Self>) {
        self.select_tab(NoteTab::Memos, cx);
    }

    #[cfg(test)]
    pub(crate) fn is_transcript_tab_selected(&self) -> bool {
        let tabs = self.tabs();
        current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs)
            == NoteTab::Transcript
    }

    /// Whether a note title rename RPC is currently in flight.
    pub fn is_renaming(&self) -> bool {
        self.busy
    }

    #[cfg(test)]
    pub(crate) fn summary_editors(&self) -> Vec<Entity<EditorPane>> {
        self.summary_editors
            .values()
            .map(|summary| summary.editor.clone())
            .collect()
    }

    /// The folder trigger: the folder's icon and path, opening the picker under
    /// it (`align` end when the chip sits on the right).
    fn folder_chip(
        &self,
        align_end: bool,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let folder = self.details.folder.clone();
        let compact = self.compact_folder;
        let open = self.folder_open;
        let glyph = self.details.folder_icon.clone();
        div()
            .relative()
            .flex_shrink_0()
            .min_w_0()
            .child(
                div()
                    .id("note-folder")
                    // The folder trigger is a combobox named by the folder path.
                    .role(gpui::Role::ComboBox)
                    .aria_label(if self.details.folder_path.is_empty() {
                        crate::i18n::t("Select folder", cx).to_owned()
                    } else {
                        crate::i18n::tf(
                            "Folder {currentPath}",
                            &[("currentPath", self.details.folder_path.as_ref())],
                            cx,
                        )
                    })
                    .aria_expanded(open)
                    .h(px(28.))
                    .rounded(radius::CONTROL)
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .text_color(colors.muted_foreground)
                    .hover(|view| view.bg(colors.accent).text_color(colors.foreground))
                    .when(open, |view| {
                        view.bg(colors.accent).text_color(colors.foreground)
                    })
                    .cursor_pointer()
                    .map(|view| {
                        if folder.is_empty() || compact {
                            view.w(px(28.)).justify_center()
                        } else {
                            view.max_w(px(144.)).min_w_0().gap_1().px(px(10.))
                        }
                    })
                    .on_hover(cx.listener(|this, hovering: &bool, _, _| {
                        this.folder_chip_hovered = *hovering;
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.folder_open {
                            this.folder_open = false;
                        } else if this.current.is_some() {
                            this.return_focus = window.focused(cx);
                            this.folder_open = true;
                            let path = this.details.folder_path.clone();
                            this.folder_picker
                                .update(cx, |picker, cx| picker.open(path, window, cx));
                        }
                        cx.notify();
                    }))
                    .group("note-folder")
                    .child(match glyph {
                        Some(glyph) => glyph.render(16.),
                        None => icon("workspace/Folder01Icon.svg", 16., colors.muted_foreground)
                            .group_hover("note-folder", |style| style.text_color(colors.foreground))
                            .when(open, |icon| icon.text_color(colors.foreground))
                            .into_any_element(),
                    })
                    .when(!folder.is_empty() && !compact, |view| {
                        view.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(colors.muted_foreground)
                                .child(folder),
                        )
                    }),
            )
            .when(open, |view| {
                let select_folder = crate::i18n::t_resolved("Select folder", cx);
                let popover = crate::i18n::locale_scope(
                    "note-folder-picker-locale",
                    select_folder.locale,
                    resource_list::floating_menu(224.)
                        .id("note-folder-picker")
                        .a11y_dialog(select_folder.text)
                        .pb_0()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_key_down(|event: &gpui::KeyDownEvent, _, cx| {
                            if event.keystroke.key == "escape" {
                                cx.stop_propagation();
                            }
                        })
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            // The chip's own click toggles it closed.
                            if !this.folder_chip_hovered {
                                this.folder_open = false;
                                cx.notify();
                            }
                        }))
                        .child(self.folder_picker.clone()),
                );
                view.child(
                    div()
                        .absolute()
                        .top(px(32.))
                        .map(|view| {
                            if align_end {
                                view.right_0()
                            } else {
                                view.left_0()
                            }
                        })
                        .child(
                            gpui::deferred(
                                gpui::anchored()
                                    .anchor(if align_end {
                                        gpui::Anchor::TopRight
                                    } else {
                                        gpui::Anchor::TopLeft
                                    })
                                    .snap_to_window_with_margin(px(8.))
                                    .child(popover),
                            )
                            .with_priority(1),
                        ),
                )
            })
    }

    fn view_switcher(
        &self,
        tabs: &[NoteTab],
        current: &NoteTab,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let amplitude = self
            .current
            .as_ref()
            .zip(LiveState::global(cx))
            .and_then(|(session, live)| {
                live.read(cx)
                    .session(&session.summary.id)
                    .map(|live| live.amplitude)
            })
            .unwrap_or_default();
        let mode = self.mode;
        let views_label = crate::i18n::t_resolved("Session note views", cx);
        let memos_label = crate::i18n::t_shared("My notes", cx);
        let clean_copy_label = crate::i18n::t_shared("Clean copy", cx);
        let transcript_label = crate::i18n::t_shared("Full transcript", cx);
        div()
            .id("note-views")
            .a11y_group(gpui::Role::TabList, views_label.text)
            .a11y_language(views_label.locale)
            .flex()
            .flex_shrink_0()
            .h(px(32.))
            .p(px(3.))
            .gap(px(2.))
            .items_center()
            .rounded(radius::CONTROL)
            // A quiet track: blue is kept for the one main action on a screen.
            .bg(colors.muted)
            .children(tabs.iter().enumerate().map(|(index, tab)| {
                let active = tab == current;
                let summary = match tab {
                    NoteTab::Summary(id) => {
                        let template_id = self
                            .details
                            .summary_meta
                            .get(id)
                            .map(|(_, template_id)| template_id.clone())
                            .unwrap_or_default();
                        let template = self.summary_template(&template_id).cloned();
                        let (running, failed) = self
                            .current
                            .as_ref()
                            .zip(summary::SummaryJobs::try_global(cx))
                            .and_then(|(session, jobs)| {
                                jobs.read(cx)
                                    .job(&session.summary.id)
                                    .filter(|job| job.shows(id))
                                    .map(|job| (job.running(), !job.running()))
                            })
                            .unwrap_or((false, false));
                        Some((
                            self.summary_title(id, cx),
                            template,
                            (!template_id.is_empty()).then_some(template_id),
                            running,
                            failed,
                        ))
                    }
                    _ => None,
                };
                let label: SharedString = match tab {
                    NoteTab::Summary(_) => summary
                        .as_ref()
                        .map(|summary| summary.0.clone())
                        .unwrap_or_default(),
                    NoteTab::CleanCopy => clean_copy_label.clone(),
                    NoteTab::Transcript => transcript_label.clone(),
                    NoteTab::Memos => memos_label.clone(),
                };
                let target = tab.clone();
                let transcript = matches!(tab, NoteTab::Transcript);
                let recording = transcript && mode == SessionMode::Active;
                // Finalizing or running a batch.
                let finalizing = transcript
                    && (mode == SessionMode::Finalizing
                        || matches!(self.batch, Some(Job::Running { .. })));
                let group = SharedString::from(format!("note-tab-{index}"));
                let generating = summary.as_ref().is_some_and(|summary| summary.3);
                let failed = summary.as_ref().is_some_and(|summary| summary.4);
                let summary_tab = summary.is_some();
                // An inactive session with a transcript.
                let editable_transcript = matches!(tab, NoteTab::Transcript)
                    && mode == SessionMode::Inactive
                    && self.details.has_transcript;
                let transcript_editing = editable_transcript
                    && self
                        .transcript
                        .as_ref()
                        .is_some_and(|transcript| transcript.read(cx).edit_mode());
                // The app marks the template a summary used (Auto when it has none).
                let used = summary
                    .as_ref()
                    .map(|summary| summary.2.clone())
                    .unwrap_or_default();
                // Words carry the tabs; a glyph shows only while something is happening.
                let glyph_color = if active {
                    colors.foreground
                } else {
                    colors.muted_foreground
                };
                let tab_icon = if generating {
                    summary.as_ref().map(|(_, template, ..)| {
                        self.summary_glyph(template.as_ref(), true, glyph_color)
                    })
                } else if recording {
                    Some(
                        dancing_sticks(
                            "note-tab-live",
                            amplitude,
                            colors.destructive,
                            (16., 16.),
                            (2., 1.),
                        )
                        .into_any_element(),
                    )
                } else if finalizing {
                    Some(spinner("note-tab-finalizing", 14., glyph_color).into_any_element())
                } else {
                    None
                };
                div()
                    .id(("note-tab", index))
                    .a11y_tab(label.clone(), active)
                    .when(active && summary_tab, |view| {
                        view.aria_expanded(self.picker.is_some())
                    })
                    .h(px(26.))
                    .px(px(12.))
                    .gap(px(6.))
                    .rounded(radius::CONTROL)
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .when_else(
                        active,
                        |view| {
                            let summary_tab = matches!(tab, NoteTab::Summary(_));
                            view.max_w(px(if summary_tab { 224. } else { 160. }))
                                .bg(colors.background)
                                .border_1()
                                .border_color(colors.border)
                                .text_color(colors.foreground)
                        },
                        |view| {
                            view.text_color(colors.muted_foreground)
                                .hover(|view| view.text_color(colors.foreground))
                        },
                    )
                    .when(active && generating, |view| {
                        view.opacity(0.7).cursor_not_allowed()
                    })
                    .when(active && failed, |view| {
                        let red = self.error_color(colors);
                        view.text_color(red)
                    })
                    .when(
                        active && matches!(tab, NoteTab::Summary(_) | NoteTab::Memos),
                        |view| {
                            let menu = match tab {
                                NoteTab::Summary(id) => TabMenu::Summary(id.clone()),
                                _ => TabMenu::Memo,
                            };
                            view.on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    this.picker = None;
                                    this.tab_menu = Some((this.below_active_tab(), menu.clone()));
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                        },
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // The active summary tab opens the template picker.
                        if active && summary_tab {
                            if !generating && this.picker.is_none() && !this.waits_offline(cx) {
                                this.open_picker(window, cx);
                            }
                        } else if active && editable_transcript {
                            if let Some(transcript) = &this.transcript {
                                transcript.update(cx, |transcript, cx| {
                                    let editing = transcript.edit_mode();
                                    transcript.set_edit_mode(!editing, cx)
                                });
                            }
                            cx.notify();
                        } else {
                            this.select_tab(target.clone(), cx)
                        }
                    }))
                    .when(active && transcript, |view| {
                        view.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                                let position = this.below_active_tab();
                                if let Some(transcript) = &this.transcript {
                                    transcript.update(cx, |transcript, cx| {
                                        transcript.open_tab_menu(position, cx)
                                    });
                                }
                                cx.stop_propagation();
                            }),
                        )
                    })
                    .group(group)
                    .when(active, |view| {
                        let measured = self.active_tab.clone();
                        view.child(
                            canvas(|_, _, _| (), move |bounds, (), _, _| measured.set(bounds))
                                .absolute()
                                .size_full(),
                        )
                    })
                    .children(tab_icon)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .when(active, |label| label.font_weight(crate::ui::theme::MEDIUM))
                            .child(label),
                    )
                    // The transcript edit toggle: a pencil, a check while editing.
                    .when(active && editable_transcript, |view| {
                        view.child(icon(
                            if transcript_editing {
                                "editor/CheckmarkCircle02Icon.svg"
                            } else {
                                "editor/PencilEdit01Icon.svg"
                            },
                            14.,
                            colors.foreground,
                        ))
                    })
                    .when(active && summary_tab, |view| {
                        let color = if failed {
                            self.error_color(colors)
                        } else {
                            colors.foreground
                        };
                        view.relative()
                            .child(icon("editor/ArrowDown01Icon.svg", 14., color))
                            .when_some(
                                self.template_picker(used.clone(), generating, colors, cx),
                                |view, picker| {
                                    view.child(
                                        div().absolute().top(px(28.)).left_0().child(
                                            gpui::deferred(
                                                gpui::anchored()
                                                    .snap_to_window_with_margin(px(8.))
                                                    .child(picker),
                                            )
                                            .with_priority(1),
                                        ),
                                    )
                                },
                            )
                    })
            }))
    }

    /// The note's transcript view, made on first use. The full transcript renders it, and the
    /// clean copy reads its segments.
    fn ensure_transcript(
        &mut self,
        session: SessionId,
        cx: &mut Context<Self>,
    ) -> Entity<TranscriptView> {
        if let Some(transcript) = &self.transcript {
            return transcript.clone();
        }
        let (runtime, audio) = (self.runtime.clone(), self.audio.clone());
        let read_only = self.summaries_read_only;
        let transcript = cx.new(|cx| {
            let mut view = TranscriptView::new(runtime, session, cx);
            view.set_audio(audio, cx);
            if read_only {
                view.set_read_only(true, cx);
            }
            view
        });
        self.transcript_state = (false, false);
        self.transcript_events = vec![
            cx.subscribe(&transcript, |this, _, event, cx| match event {
                TranscriptEvent::ResumeListening => {
                    if this.mode == SessionMode::Inactive {
                        this.toggle_recording(cx)
                    }
                }
                TranscriptEvent::OpenSettings => cx.emit(WorkspaceEvent::Product(
                    crate::contracts::ProductRoute::Transcription,
                )),
            }),
            cx.observe(&transcript, |this, transcript, cx| {
                let view = transcript.read(cx);
                let state = (view.has_blocking_drafts(cx), view.edit_mode());
                // The clean copy is drawn here from the view's segments, so it follows them.
                if this.transcript_state != state || this.view == Some(NoteTab::CleanCopy) {
                    this.transcript_state = state;
                    cx.notify();
                }
            }),
        ];
        self.transcript = Some(transcript.clone());
        transcript
    }

    /// The clean copy: each speaker's turn as one paragraph, without the ums and ahs.
    fn clean_copy_view(
        &self,
        transcript: Entity<TranscriptView>,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let paragraphs = transcript.read(cx).clean_paragraphs();
        if paragraphs.is_empty() {
            return div()
                .p_4()
                .child(loading_skeleton(colors))
                .into_any_element();
        }
        let copy = crate::i18n::t_resolved("Copy", cx);
        let hover = colors.accent;
        div()
            .id("clean-copy")
            .size_full()
            .overflow_y_scroll()
            // The transcript's text inset (its px_1 row inside px_2), so views line up with the tabs.
            .px_3()
            .pt_2()
            .pb_10()
            .child(
                div()
                    .max_w(px(680.))
                    .flex()
                    .flex_col()
                    .gap_5()
                    .child(
                        div().flex().justify_end().child(
                            div()
                                .id("clean-copy-copy")
                                .a11y_button(copy.text)
                                .a11y_language(copy.locale)
                                .h(px(28.))
                                .px_3()
                                .flex()
                                .items_center()
                                .gap_2()
                                .rounded(radius::CONTROL)
                                .border_1()
                                .border_color(colors.border)
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(colors.foreground)
                                .cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .on_click(move |_, _, cx| {
                                    transcript
                                        .update(cx, |transcript, cx| transcript.copy_clean(cx))
                                })
                                .child(icon("chat/CopyIcon.svg", 14., colors.foreground))
                                .child(copy.text),
                        ),
                    )
                    .children(paragraphs.into_iter().map(|(speaker, text)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .text_color(colors.muted_foreground)
                                    .child(speaker),
                            )
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .line_height(px(24.))
                                    .text_color(colors.foreground)
                                    .child(text),
                            )
                    })),
            )
            .into_any_element()
    }

    /// The session top audio player, shown above the transcript once audio is saved.
    fn top_player(&mut self, colors: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.mode != SessionMode::Inactive {
            return None;
        }
        let path = self.audio.clone()?;
        let playback = cx.try_global::<MeetingServices>()?.playback.clone();
        let player = self
            .player
            .get_or_insert_with(|| {
                let recording = self
                    .current
                    .as_ref()
                    .map(|session| (self.runtime.clone(), session.summary.id.clone()));
                cx.new(|cx| {
                    let mut player = PlayerView::new(playback, cx);
                    player.open(path, cx);
                    if let Some((runtime, session)) = recording {
                        player.set_recording(runtime, session);
                    }
                    player
                })
            })
            .clone();
        Some(
            div().flex_shrink_0().px_1().pt_1().pb_2().child(
                div()
                    .rounded(radius::CONTROL)
                    .overflow_hidden()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.card.opacity(0.8))
                    .child(player),
            ),
        )
    }

    /// The header meeting control: Record, Pause/Resume and Stop while live, and nothing while
    /// the transcript finalizes or once the meeting is over.
    fn meeting_control(&self, colors: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        (self.mode != SessionMode::Finalizing && !self.meeting_over()).then(|| {
            div()
                .flex()
                .items_center()
                .when(self.mode == SessionMode::Active, |row| {
                    row.child(self.pause_button(colors, cx))
                })
                .child(self.meeting_button(colors, cx))
        })
    }

    /// Pause while recording; swaps to the primary Resume button while paused.
    fn pause_button(&self, colors: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let paused = self.live_paused(cx);
        let pending = self.pause_pending;
        let control = crate::i18n::t_resolved(if paused { "Resume" } else { "Pause" }, cx);
        let icon_path = if paused {
            "meeting/PlayIcon.svg"
        } else {
            "meeting/PauseIcon.svg"
        };
        let icon_color = if paused {
            colors.primary_foreground
        } else {
            colors.foreground
        };
        div()
            .id("pause-note")
            .ml_1()
            .h(px(28.))
            .pl(px(8.))
            .pr(px(12.))
            .rounded(radius::CONTROL)
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .border_1()
            .border_color(if paused {
                colors.primary
            } else {
                colors.border
            })
            .text_sm()
            .line_height(px(20.))
            .font_weight(crate::ui::theme::MEDIUM)
            .a11y_button(control.text)
            .a11y_language(control.locale)
            .a11y_disabled(pending)
            .when(paused, |view| {
                view.bg(colors.primary)
                    .text_color(colors.primary_foreground)
                    .hover(move |style| style.bg(colors.primary.opacity(0.9)))
            })
            .when(!paused, |view| {
                view.bg(colors.card)
                    .text_color(colors.foreground)
                    .hover(|style| style.bg(colors.accent))
            })
            .when(!pending, |view| {
                view.cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_recording_pause(cx)))
            })
            .child(icon(icon_path, 12., icon_color))
            .child(control.text)
    }

    fn meeting_button(&self, colors: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.mode == SessionMode::Active;
        let starting =
            !recording && self.starting.is_some() && self.starting.as_ref() == self.session_id();
        let control = crate::i18n::t_resolved(
            if recording {
                "Stop"
            } else if starting {
                "Starting…"
            } else {
                "Record"
            },
            cx,
        );
        div()
            .id("record-note")
            .mx_1()
            .h(px(28.))
            .pl(px(8.))
            .pr(px(12.))
            .rounded(radius::CONTROL)
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .border_1()
            .border_color(colors.border)
            .when(recording, |view| view.bg(colors.card))
            .when(starting, |view| view.opacity(0.7))
            .hover(|view| view.bg(colors.accent))
            .text_sm()
            .line_height(px(20.))
            .font_weight(crate::ui::theme::MEDIUM)
            .text_color(colors.foreground)
            .cursor_pointer()
            .a11y_button(control.text)
            .a11y_language(control.locale)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_recording(cx)))
            .map(|view| {
                if recording {
                    view.child(icon("editor/SquareIcon.svg", 12., colors.destructive))
                        .child(control.text)
                } else {
                    view.child(record_mark(colors)).child(control.text)
                }
            })
            .into_any_element()
    }

    /// The speech-model download line shown in the note until the model is ready.
    fn speech_model_status(&self, colors: &Theme, cx: &gpui::App) -> Option<AnyElement> {
        use crate::product::local::models::{
            SpeechModelLine, current_speech_model_notice, retry_speech_model_download,
        };
        let (_, stage) = current_speech_model_notice(cx)?;
        match stage.line(crate::i18n::current_locale(cx))? {
            SpeechModelLine::Downloading {
                label,
                size,
                percent,
                locale,
            } => {
                let summary = format!("{label}, {size}");
                Some(
                    div()
                        .id("note-speech-model")
                        .a11y_status(summary, false)
                        .a11y_language(locale)
                        .flex_none()
                        .px_3()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .text_color(colors.foreground)
                        .child(div().id("note-speech-model-label").child(label))
                        .child(
                            div()
                                .id("note-speech-model-bar")
                                .w(px(140.))
                                .h(px(4.))
                                .rounded(radius::ROUND)
                                .bg(colors.border)
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(percent as f32 / 100.))
                                        .rounded(radius::ROUND)
                                        .bg(colors.primary),
                                ),
                        )
                        .child(
                            div()
                                .id("note-speech-model-size")
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(size),
                        )
                        .into_any_element(),
                )
            }
            SpeechModelLine::Failed {
                message,
                retry,
                locale,
            } => Some(
                div()
                    .id("note-speech-model")
                    .a11y_status(message.clone(), false)
                    .a11y_language(locale)
                    .flex_none()
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .id("note-speech-model-error")
                            .text_color(colors.destructive)
                            .child(message),
                    )
                    .child(
                        div()
                            .id("note-speech-model-retry")
                            .a11y_button(retry.clone())
                            .a11y_language(locale)
                            .h(px(28.))
                            .px_3()
                            .rounded(radius::CONTROL)
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(colors.primary)
                            .text_color(colors.primary_foreground)
                            .text_xs()
                            .font_weight(crate::ui::theme::MEDIUM)
                            .cursor_pointer()
                            .hover(|style| style.bg(colors.primary.opacity(0.9)))
                            .child(retry)
                            .on_click(|_, _, cx| retry_speech_model_download(cx)),
                    )
                    .into_any_element(),
            ),
        }
    }

    fn header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let tabs = self.tabs();
        let current = current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs);
        let switcher = tabs.len() > 1;
        let breadcrumb = !switcher && self.mode == SessionMode::Inactive && !self.meeting_over();
        // The breadcrumb title fits the title and its placeholder, capped at
        // 224px; the input itself draws 14px text.
        let title_width = {
            let font = window.text_style().font();
            let measure = |text: &str| {
                let run = gpui::TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color: colors.foreground,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window
                    .text_system()
                    .shape_line(text.to_owned().into(), px(14.), &[run], None)
                    .width
            };
            let title = self.title.read(cx).buffer.text.clone();
            let untitled = crate::i18n::t("Untitled", cx);
            (measure(&title).max(measure(untitled)) + px(2.)).min(px(224.))
        };
        div()
            .flex()
            .h(px(crate::zoom::TOP_BAR))
            .flex_shrink_0()
            // A standalone window's header starts after the macOS traffic lights.
            .pl(if !cfg!(target_os = "macos") {
                px(12.)
            } else if self.standalone {
                crate::zoom::window_controls_gutter(cx) + px(4.)
            } else if !self.sidebar_expanded {
                // The header gutter clears the collapsed sidebar's toggle.
                crate::zoom::window_controls_gutter(cx) + px(36.)
            } else {
                px(12.)
            })
            .pr(px(8.))
            .items_center()
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, window, cx| window.blur(cx))
            .when(switcher, |view| {
                view.child(self.view_switcher(&tabs, &current, colors, cx))
            })
            .when(breadcrumb, |view| {
                view.child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap_1()
                        .child(self.folder_chip(false, colors, cx))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(colors.muted_foreground)
                                .child("/"),
                        )
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .w(title_width)
                                .child(self.title.clone()),
                        ),
                )
            })
            .child(div().flex_1().min_w_0())
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .when(!breadcrumb, |view| {
                        view.child(self.folder_chip(true, colors, cx))
                    })
                    .children(self.meeting_control(colors, cx))
                    .child({
                        let more = crate::i18n::t_resolved("More", cx);
                        div()
                            .id("note-more")
                            .a11y_button(more.text)
                            .a11y_language(more.locale)
                            .aria_expanded(self.menu)
                            .size(px(28.))
                            .rounded(radius::CONTROL)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(colors.muted_foreground)
                            .hover(|view| view.bg(colors.accent).text_color(colors.foreground))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.menu {
                                    this.close_menu(window, cx);
                                } else {
                                    this.return_focus = window.focused(cx);
                                    this.menu_note_content = this.current_note_has_content(cx);
                                    this.menu = true;
                                    this.menu_index = None;
                                    this.always_on_top =
                                        crate::platform::window_level::window_level(cx)
                                            .always_on_top(window)
                                            .ok();
                                    this.menu_focus.focus(window, cx);
                                    cx.notify();
                                }
                            }))
                            .group("note-more")
                            .child(
                                icon(
                                    "editor/MoreHorizontalIcon.svg",
                                    16.,
                                    colors.muted_foreground,
                                )
                                .group_hover("note-more", |style| {
                                    style.text_color(colors.foreground)
                                }),
                            )
                    }),
            )
    }

    fn menu(&self, colors: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self.menu_items(cx);
        let more = crate::i18n::t_resolved("More", cx);
        let red = colors.destructive;
        let submenu = self.meeting_info.as_ref().map(|(info, _)| info.clone());
        div()
            .id("note-actions")
            .a11y_group(gpui::Role::Menu, more.text)
            .a11y_language(more.locale)
            .absolute()
            .top(px(39.))
            .right(px(8.))
            .w(px(224.))
            .occlude()
            .track_focus(&self.menu_focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => this.close_menu(window, cx),
                    "up" => this.step_menu(false, cx),
                    "down" => this.step_menu(true, cx),
                    "right" => {
                        let items = this.menu_items(cx);
                        if this
                            .menu_index
                            .and_then(|index| items.get(index))
                            .map(|item| item.action)
                            == Some(MenuAction::MeetingInfo)
                        {
                            this.open_meeting_info(cx);
                        }
                    }
                    "left" => this.meeting_info = None,
                    "enter" => {
                        let items = this.menu_items(cx);
                        if let Some(item) = this.menu_index.and_then(|index| items.get(index)) {
                            this.choose_menu(item.action, window, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div()
                    .p(px(6.))
                    .rounded(radius::LG)
                    .border_1()
                    .border_color(colors.app_floating_border)
                    .bg(colors.app_floating_panel)
                    .text_color(colors.popover_foreground)
                    .children(items.into_iter().enumerate().flat_map(|(index, item)| {
                        let separator = item.separator_before.then(|| {
                            div()
                                .mx(px(-4.))
                                .my_1()
                                .h(px(1.))
                                .bg(colors.muted)
                                .into_any_element()
                        });
                        let destructive = item.action == MenuAction::Delete;
                        let sub_open =
                            item.action == MenuAction::MeetingInfo && self.meeting_info.is_some();
                        let highlighted = self.menu_index == Some(index) || sub_open;
                        let action = item.action;
                        let row = div()
                            .id(("note-action", index))
                            .map(|row| {
                                if item.action == MenuAction::AlwaysOnTop {
                                    row.a11y_menu_check(item.label, item.checked)
                                } else {
                                    row.a11y_menu_item(item.label)
                                }
                            })
                            .a11y_disabled(item.disabled)
                            .when(item.action == MenuAction::MeetingInfo, |row| {
                                row.aria_expanded(sub_open)
                            })
                            .when(self.menu_index == Some(index), |row| {
                                row.aria_active_descendant()
                            })
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py(px(6.))
                            .rounded(radius::CONTROL)
                            .text_sm()
                            .line_height(px(20.))
                            .when(destructive, |view| view.text_color(red))
                            // A submenu opens on hover and closes over any other row.
                            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                                if !*hovering {
                                    return;
                                }
                                if action == MenuAction::MeetingInfo {
                                    this.open_meeting_info(cx);
                                } else if this.meeting_info.take().is_some() {
                                    cx.notify();
                                }
                            }))
                            .when_else(
                                item.disabled,
                                |view| view.opacity(0.5),
                                |view| {
                                    view.cursor_pointer()
                                        .when(highlighted, |view| {
                                            view.bg(if destructive {
                                                colors.alert
                                            } else {
                                                colors.accent
                                            })
                                        })
                                        .hover(|view| {
                                            view.bg(if destructive {
                                                colors.alert
                                            } else {
                                                colors.accent
                                            })
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.choose_menu(action, window, cx)
                                        }))
                                        // Without this, GPUI answers a press with a synthetic
                                        // click at the row's center, which depends on hit testing.
                                        .a11y_press(cx, move |this, window, cx| {
                                            this.choose_menu(action, window, cx)
                                        })
                                },
                            )
                            .child(icon(
                                item.icon,
                                16.,
                                if destructive {
                                    red
                                } else {
                                    colors.popover_foreground
                                },
                            ))
                            .child(div().flex_1().child(item.label))
                            .when(item.action == MenuAction::MeetingInfo, |view| {
                                view.child(icon(
                                    "editor/ArrowRight01Icon.svg",
                                    16.,
                                    colors.popover_foreground,
                                ))
                            })
                            .when(item.checked, |view| {
                                view.child(icon(
                                    "editor/CheckIcon.svg",
                                    16.,
                                    colors.popover_foreground,
                                ))
                            })
                            .into_any_element();
                        separator.into_iter().chain([row])
                    })),
            )
            // The submenu flips to the menu's left with a 4px gap, level with its top.
            .when_some(submenu, |view, info| {
                let meeting_info = crate::i18n::t_resolved("Meeting info", cx);
                view.child(
                    div()
                        .id("meeting-info-submenu")
                        .a11y_group(gpui::Role::Group, meeting_info.text)
                        .a11y_language(meeting_info.locale)
                        .absolute()
                        .top_0()
                        .right(px(228.))
                        .w(px(288.))
                        .occlude()
                        .child(info),
                )
            })
    }

    /// The menu is modal: a press outside closes the menu and goes nowhere else.
    fn menu_backdrop(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        gpui::deferred(
            gpui::anchored()
                .position(gpui::point(px(0.), px(0.)))
                .child(
                    div()
                        .id("note-actions-backdrop")
                        .w(window.viewport_size().width)
                        .h(window.viewport_size().height)
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| this.close_menu(window, cx)),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _, window, cx| this.close_menu(window, cx)),
                        ),
                ),
        )
        .with_priority(1)
    }

    /// Where a tab menu opens: 6px under the active tab's left edge.
    fn below_active_tab(&self) -> Point<Pixels> {
        let tab = self.active_tab.get();
        gpui::point(tab.left(), tab.bottom() + px(6.))
    }

    /// The Memos and Summary tabs' right-click menus.
    fn tab_menu_view(
        &self,
        position: Point<Pixels>,
        menu: TabMenu,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let items = self.tab_menu_items(&menu, cx);
        gpui::deferred(
            gpui::anchored()
                .position(position)
                .snap_to_window_with_margin(px(8.))
                .child(
                    resource_list::context_menu(colors)
                        .id("note-tab-menu")
                        .role(gpui::Role::Menu)
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.tab_menu = None;
                            cx.notify();
                        }))
                        .children(items.into_iter().flat_map(|(msgid, disabled, separated)| {
                            let menu = menu.clone();
                            let label = crate::i18n::t_resolved(msgid, cx);
                            let separator = separated.then(|| {
                                div().my_1().h(px(1.)).bg(colors.border).into_any_element()
                            });
                            let row = crate::i18n::locale_scope(
                                SharedString::from(format!("note-tab-menu-locale-{msgid}")),
                                label.locale,
                                div()
                                    .id(SharedString::from(format!("note-tab-menu-{msgid}")))
                                    .a11y_menu_item(label.text)
                                    .a11y_disabled(disabled)
                                    .h(px(30.))
                                    .px_3()
                                    .rounded(radius::CONTROL)
                                    .flex()
                                    .items_center()
                                    .text_sm()
                                    .when_else(
                                        disabled,
                                        |row| row.opacity(0.5),
                                        |row| {
                                            row.cursor_pointer()
                                                .hover(|style| style.bg(colors.accent))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.choose_tab_menu(menu.clone(), msgid, cx)
                                                }))
                                        },
                                    )
                                    .child(label.text),
                            )
                            .into_any_element();
                            separator.into_iter().chain([row])
                        })),
                ),
        )
        .with_priority(1)
    }
}

/// A red squircle dot over a pinging halo (scale to 2x and fade out over the first 75% of
/// each second).
fn record_mark(colors: Theme) -> impl IntoElement {
    let red = colors.destructive;
    div()
        .size(px(12.))
        .relative()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .child(
            div()
                .absolute()
                .rounded(radius::CONTROL)
                .bg(red.opacity(0.4))
                .with_animation(
                    "record-ping",
                    Animation::new(Duration::from_secs(1)).repeat(),
                    |halo, delta| {
                        let progress = 1. - (1. - (delta / 0.75).min(1.)).powi(3);
                        let size = 10. * (1. + progress);
                        halo.size(px(size))
                            .top(px(6. - size / 2.))
                            .left(px(6. - size / 2.))
                            .opacity(1. - progress)
                    },
                ),
        )
        .child(div().size(px(8.)).rounded(radius::CONTROL).bg(red))
}

/// GPUI svgs do not inherit text color, so every icon names its own.
fn icon(path: &'static str, size: f32, color: Hsla) -> gpui::Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

/// The loading bars, without the pulse.
fn loading_skeleton(colors: Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .px_4()
        .py_5()
        .child(
            div()
                .h_5()
                .w(gpui::relative(0.6))
                .rounded(radius::SM)
                .bg(colors.muted),
        )
        .child(
            div()
                .h_4()
                .w(gpui::relative(0.8))
                .rounded(radius::SM)
                .bg(colors.muted.opacity(0.8)),
        )
        .child(
            div()
                .h_4()
                .w(gpui::relative(2. / 3.))
                .rounded(radius::SM)
                .bg(colors.muted.opacity(0.7)),
        )
}

impl Drop for NoteView {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.templates_cancel.cancel();
    }
}

impl Render for NoteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let summary = self.current.as_ref().map(|session| &session.summary);
        if let Some(gate) = super::note_lock::gate(summary, window, cx) {
            return gate;
        }
        self.refresh_details_lock(cx);
        let colors = theme(window);
        let compact_folder = self.compact_folder;
        let entity = cx.entity().downgrade();
        let pending = self.details_pending();
        // Hiding the body drops the memo editor's focus, which a freshly opened note starts with.
        if let Some(memo) = self.memo_editor().map(|memo| memo.focus_handle(cx)) {
            if pending {
                self.refocus_memo |= memo.is_focused(window);
            } else if std::mem::take(&mut self.refocus_memo) {
                window.defer(cx, move |window, cx| memo.focus(window, cx));
            }
        }
        let ready = self.current.is_some() && !self.loading && !pending;
        let tabs = self.tabs();
        let current = current_tab(self.view.as_ref(), self.mode == SessionMode::Active, &tabs);
        let body = match &current {
            NoteTab::Summary(id) if ready => self.summary_view(&id.clone(), window, cx),
            NoteTab::CleanCopy if ready => self.current.clone().map(|session| {
                let transcript = self.ensure_transcript(session.summary.id.clone(), cx);
                self.clean_copy_view(transcript, colors, cx)
            }),
            NoteTab::Transcript if ready => self.current.clone().map(|session| {
                let transcript = self.ensure_transcript(session.summary.id.clone(), cx);
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .when_some(self.top_player(colors, cx), |view, player| {
                        view.child(player)
                    })
                    .child(div().flex_1().min_h_0().child(transcript))
                    .into_any_element()
            }),
            _ => self.content.clone().map(|content| {
                div()
                    .relative()
                    .size_full()
                    .child(content)
                    .children(self.memo_templates_overlay(colors, cx))
                    .into_any_element()
            }),
        };
        // The audio drop target wraps the memo and summary editors.
        let body = match (body, &self.current) {
            (Some(content), Some(session)) if current != NoteTab::Transcript => Some(
                upload::audio_drop_target(
                    content,
                    colors,
                    self.runtime.clone(),
                    session.summary.id.clone(),
                    window,
                    cx,
                )
                .into_any_element(),
            ),
            (body, _) => body,
        };
        let target = ready.then(|| self.find_target(&current)).flatten();
        let searchable = target.is_some();
        self.find.update(cx, |find, cx| {
            let replace = target.as_ref().is_some_and(|(_, replace)| *replace);
            find.set_target(target.map(|(target, _)| target), replace, cx)
        });
        let find_shown = searchable && self.find.read(cx).visible();
        // The note's name heads every view but the summary, whose editor carries it as its
        // first line. Without tabs the header already shows the name.
        let note_title =
            (ready && tabs.len() > 1 && !matches!(current, NoteTab::Summary(_))).then(|| {
                let title = self.title.read(cx).buffer.text.trim().to_owned();
                div()
                    .flex_none()
                    .px_3()
                    .pt_2()
                    .pb_4()
                    .truncate()
                    .font_family(crate::ui::theme::serif_font(cx))
                    .font_weight(crate::ui::theme::SERIF_WEIGHT)
                    .text_size(px(30.))
                    .line_height(px(36.))
                    .text_color(colors.foreground)
                    .child(if title.is_empty() {
                        crate::i18n::t_shared("Untitled", cx)
                    } else {
                        SharedString::from(title)
                    })
            });
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            // Breathing room from the sidebar's edge, and from the window edge when it's folded.
            .when(!self.sidebar_expanded && !self.standalone, |view| {
                view.px(px(24.))
            })
            .when(self.sidebar_expanded && !self.standalone, |view| {
                view.pl(px(32.)).pr(px(16.))
            })
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let handled = if event.keystroke.key == "escape" {
                    let find = this.find.clone();
                    let close = this.searchable() && find.read(cx).visible();
                    if close {
                        find.update(cx, |find, cx| find.dismiss(window, cx));
                    }
                    close
                } else {
                    this.find_shortcut(event, window, cx)
                };
                if handled {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && this.title.focus_handle(cx).is_focused(window)
                    && this.title.read(cx).buffer.marked.is_none()
                    && this.has_unsaved_title(cx)
                {
                    this.restore_title(cx);
                    cx.stop_propagation();
                }
            }))
            .when(ready, |view| view.child(self.header(window, cx)))
            .when(ready, |view| view.child(self.pending_edits.clone()))
            .when(find_shown, |view| {
                view.child(div().px_3().pt_1().child(self.find.clone()))
            })
            .when(self.loading || pending, |view| {
                view.child(loading_skeleton(colors))
            })
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let compact = bounds.size.width < px(480.);
                        if compact != compact_folder {
                            window.defer(cx, move |_, cx| {
                                let _ = entity.update(cx, |this, cx| {
                                    if this.compact_folder != compact {
                                        this.compact_folder = compact;
                                        cx.notify();
                                    }
                                });
                            });
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(self.waiting_line(colors, cx))
            .when_some(self.speech_model_status(&colors, cx), |view, status| {
                view.child(status)
            })
            .children(
                self.clock
                    .recording_gaps(&self.details.metadata_json, crate::i18n::current_locale(cx))
                    .into_iter()
                    .map(|line| {
                        div()
                            .px_3()
                            .py_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child(div().w(px(16.)).h(px(1.)).bg(colors.border))
                            .child(line)
                            .child(div().flex_1().h(px(1.)).bg(colors.border))
                    }),
            )
            .when(!self.message.is_empty(), |view| {
                view.child(
                    div()
                        .id("note-message")
                        .a11y_status(self.message.clone(), self.rename_error)
                        .px_3()
                        .py_1()
                        .text_sm()
                        .text_color(colors.muted_foreground)
                        .child(self.message.clone())
                        .when(
                            self.message == crate::i18n::t("Sign in to record", cx),
                            |view| {
                                let sign_in = crate::i18n::t_resolved("Sign in", cx);
                                view.child(
                                    div()
                                        .id("sign-in-to-record")
                                        .a11y_button(sign_in.text)
                                        .a11y_language(sign_in.locale)
                                        .cursor_pointer()
                                        .text_color(colors.foreground)
                                        .child(sign_in.text)
                                        .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx))),
                                )
                            },
                        )
                        .when(self.rename_error, |view| {
                            let retry = crate::i18n::t_resolved("Retry", cx);
                            let restore = crate::i18n::t_resolved("Restore", cx);
                            view.child(
                                div()
                                    .flex()
                                    .gap_3()
                                    .child(
                                        div()
                                            .id("retry-title")
                                            .a11y_button(retry.text)
                                            .a11y_language(retry.locale)
                                            .cursor_pointer()
                                            .child(retry.text)
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.rename(cx)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("restore-title")
                                            .a11y_button(restore.text)
                                            .a11y_language(restore.locale)
                                            .cursor_pointer()
                                            .child(restore.text)
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.restore_title(cx)
                                                }),
                                            ),
                                    ),
                            )
                        }),
                )
            })
            .children(ready.then(|| self.conflict_banner(colors, cx)).flatten())
            .children(note_title)
            .when_some(body.filter(|_| !pending), |view, content| {
                view.child(div().flex().flex_col().flex_1().min_h_0().child(content))
            })
            .when(self.menu, |view| {
                view.child(self.menu_backdrop(window, cx))
                    .child(gpui::deferred(self.menu(colors, cx)).with_priority(2))
            })
            .when_some(self.tab_menu.clone(), |view, (position, menu)| {
                view.child(self.tab_menu_view(position, menu, colors, cx))
            })
            .when_some(
                self.export.as_ref().map(|(modal, _)| modal.clone()),
                |view, modal| view.child(modal),
            )
            .children(self.history_dialog(colors, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_tabs_follow_switcher_rules() {
        let summary: Arc<str> = "summary-1".into();
        let tabs = note_tabs(std::slice::from_ref(&summary), true);
        assert_eq!(
            tabs,
            [
                NoteTab::Summary(summary.clone()),
                NoteTab::CleanCopy,
                NoteTab::Transcript,
                NoteTab::Memos
            ]
        );
        assert_eq!(
            current_tab(None, false, &tabs),
            NoteTab::Summary(summary.clone())
        );
        assert_eq!(current_tab(None, true, &tabs), NoteTab::Memos);
        let gone = NoteTab::Summary("removed".into());
        assert_eq!(
            current_tab(Some(&gone), false, &tabs),
            NoteTab::Summary(summary)
        );
        assert_eq!(
            current_tab(Some(&NoteTab::Transcript), false, &note_tabs(&[], false)),
            NoteTab::Memos
        );
    }

    #[test]
    fn overflow_menu_separates_only_groups_that_have_rows() {
        let row = |action| MenuItem::new(action, "", "");
        let rows = menu_rows(vec![
            vec![row(MenuAction::MeetingInfo)],
            vec![],
            vec![row(MenuAction::Export), row(MenuAction::OpenWindow)],
        ]);
        assert_eq!(
            rows.iter()
                .map(|row| (row.action, row.separator_before))
                .collect::<Vec<_>>(),
            [
                (MenuAction::MeetingInfo, false),
                (MenuAction::Export, true),
                (MenuAction::OpenWindow, false)
            ]
        );
    }

    #[test]
    fn command_option_arrows_cycle_the_note_views() {
        let tabs = note_tabs(&["summary".into()], true);
        assert_eq!(
            adjacent_tab(&tabs, &NoteTab::Memos, true),
            Some(NoteTab::Summary("summary".into()))
        );
        assert_eq!(
            adjacent_tab(&tabs, &NoteTab::CleanCopy, false),
            Some(NoteTab::Summary("summary".into()))
        );
    }

    struct FakeLevel(std::cell::Cell<bool>);

    impl crate::platform::window_level::WindowLevel for FakeLevel {
        fn always_on_top(&self, _: &Window) -> desktop_runtime::Result<bool> {
            Ok(self.0.get())
        }

        fn set_always_on_top(&self, _: &Window, on: bool) -> desktop_runtime::Result<()> {
            self.0.set(on);
            Ok(())
        }
    }

    #[gpui::test]
    fn always_on_top_sets_the_window_level_and_stays_open(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let level = std::rc::Rc::new(FakeLevel(std::cell::Cell::new(false)));
        cx.update(|cx| cx.set_global(crate::platform::window_level::WindowLevels(level.clone())));
        let window = cx.add_window(|window, cx| NoteView::new(runtime.clone(), window, cx));
        window
            .update(cx, |note, window, cx| {
                note.menu = true;
                note.always_on_top = crate::platform::window_level::window_level(cx)
                    .always_on_top(window)
                    .ok();
                note.choose_menu(MenuAction::AlwaysOnTop, window, cx);
                assert!(note.menu);
                let item = note
                    .menu_items(cx)
                    .into_iter()
                    .find(|item| item.action == MenuAction::AlwaysOnTop)
                    .unwrap();
                assert!(item.checked && !item.disabled);
            })
            .unwrap();
        assert!(level.0.get());
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    /// The audio drop target around the note body leaves the summary editor its height, so
    /// the Summary tab shows its text below its tabs.
    #[gpui::test]
    fn summary_editor_is_not_collapsed_by_the_audio_drop_target(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let open = futures::executor::block_on(
            runtime
                .create_note("Design critique".into())
                .unwrap()
                .receive(),
        )
        .unwrap();
        let session = open.summary.id.clone();
        let body = json!({"type": "doc", "content": [
            {"type": "heading", "attrs": {"level": 2}, "content": [{"type": "text", "text": "Decisions"}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "Keep the calendar step optional."}]}
        ]})
        .to_string();
        let id = session.clone();
        let insert = runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "INSERT INTO session_documents (id, session_id, kind, title, body_format, body, sort_order)
                         VALUES ('critique-summary', ?, 'summary', '', 'prosemirror_json', ?, 0)"
                            .into(),
                        vec![json!(id), json!(body)],
                    )
                    .await
                    .map_err(|error| {
                        desktop_runtime::ServiceError::Failed(error.to_string().into())
                    })
            })
            .unwrap();
        futures::executor::block_on(insert.receive()).unwrap();
        cx.update(crate::ui::theme::UiFonts::init);
        let (note, cx) =
            cx.add_window_view(|window, cx| NoteView::new(runtime.clone(), window, cx));
        note.update(cx, |note, cx| note.open(session, cx));
        let mut summary = None;
        for _ in 0..12_000 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            summary = cx.debug_bounds("summary-editor");
            if summary.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let summary = summary.expect("the Summary tab shows its editor");
        assert!(
            summary.size.height > px(200.),
            "summary editor collapsed to {summary:?}"
        );
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    /// A note with a memo and real summaries, shown in a test window.
    struct SummaryFixture {
        runtime: RuntimeHandle,
        open: OpenSession,
        note: Entity<NoteView>,
        _directory: tempfile::TempDir,
    }

    fn summary_body(title: &str, text: &str) -> String {
        json!({"type": "doc", "content": [
            {"type": "heading", "attrs": {"level": 1}, "content": [{"type": "text", "text": title}]},
            {"type": "paragraph", "content": [{"type": "text", "text": text}]}
        ]})
        .to_string()
    }

    fn execute(runtime: &RuntimeHandle, sql: &'static str, params: Vec<Value>) -> Vec<Value> {
        let reply = runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(sql.into(), params)
                    .await
                    .map_err(|error| {
                        desktop_runtime::ServiceError::Failed(error.to_string().into())
                    })
            })
            .unwrap();
        futures::executor::block_on(reply.receive()).unwrap()
    }

    fn stored_body(runtime: &RuntimeHandle, id: &str) -> String {
        execute(
            runtime,
            "SELECT body FROM session_documents WHERE id = ?",
            vec![json!(id)],
        )[0]["body"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    fn settle(
        cx: &mut gpui::VisualTestContext,
        done: impl Fn(&mut gpui::VisualTestContext) -> bool,
    ) {
        for _ in 0..12_000 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the note did not settle");
    }

    fn summary_fixture<'a>(
        cx: &'a mut gpui::TestAppContext,
        title: &str,
        summaries: &[&'static str],
    ) -> (SummaryFixture, &'a mut gpui::VisualTestContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let open =
            futures::executor::block_on(runtime.create_note(title.into()).unwrap().receive())
                .unwrap();
        for (order, id) in summaries.iter().enumerate() {
            execute(
                &runtime,
                "INSERT INTO session_documents (id, session_id, kind, title, body_format, body, sort_order)
                 VALUES (?, ?, 'summary', '', 'prosemirror_json', ?, ?)",
                vec![
                    json!(id),
                    json!(open.summary.id),
                    json!(summary_body(title, "Body")),
                    json!(order),
                ],
            );
        }
        cx.update(crate::ui::theme::UiFonts::init);
        let (note, cx) =
            cx.add_window_view(|window, cx| NoteView::new(runtime.clone(), window, cx));
        note.update(cx, |note, cx| note.open(open.summary.id.clone(), cx));
        let first = DocumentId(summaries[0].into());
        settle(cx, |cx| {
            note.read_with(cx, |note, _| note.summary_editors.contains_key(&first))
        });
        let fixture = SummaryFixture {
            runtime,
            open,
            note,
            _directory: directory,
        };
        (fixture, cx)
    }

    fn summary_editor(
        note: &Entity<NoteView>,
        id: &str,
        cx: &mut gpui::VisualTestContext,
    ) -> Entity<EditorPane> {
        note.read_with(cx, |note, _| {
            note.summary_editors[&DocumentId(id.into())].editor.clone()
        })
    }

    /// Replaces a summary's content once its editor has loaded it.
    fn edit_summary(editor: &Entity<EditorPane>, body: String, cx: &mut gpui::VisualTestContext) {
        settle(cx, |cx| {
            editor.update(cx, |editor, cx| {
                if !editor.is_dirty() {
                    editor.replace_content(&body, cx)
                }
            });
            editor.read_with(cx, |editor, _| editor.is_dirty())
        });
    }

    /// Switching summaries keeps a summary whose save lost to another revision, and its
    /// conflict stays on that summary, where the banner and the guards see it.
    #[gpui::test]
    fn a_summary_draft_that_lost_its_save_survives_switching_summaries(
        cx: &mut gpui::TestAppContext,
    ) {
        let (fixture, cx) = summary_fixture(cx, "Sync", &["first", "second"]);
        let (note, runtime) = (fixture.note.clone(), fixture.runtime.clone());
        let memo = stored_body(&runtime, &fixture.open.summary.id.0);
        let editor = summary_editor(&note, "first", cx);
        edit_summary(&editor, summary_body("Sync", "Mine"), cx);
        // Another writer saves the summary before the draft's debounced save runs.
        execute(
            &runtime,
            "UPDATE session_documents SET body = ?,
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 second')
             WHERE id = 'first'",
            vec![json!(summary_body("Sync", "Theirs"))],
        );
        settle(cx, |cx| {
            note.read_with(cx, |note, cx| !note.conflicted_editors(cx).is_empty())
        });
        note.update(cx, |note, cx| {
            note.select_tab(NoteTab::Summary("second".into()), cx)
        });
        let second = DocumentId("second".into());
        settle(cx, |cx| {
            note.read_with(cx, |note, _| note.summary_editors.contains_key(&second))
        });
        let other =
            futures::executor::block_on(runtime.create_note("Other".into()).unwrap().receive())
                .unwrap();
        note.update(cx, |note, cx| note.open(other.summary.id, cx));
        cx.run_until_parked();
        assert_eq!(
            note.read_with(cx, |note, _| note.session_id().cloned()),
            Some(fixture.open.summary.id.clone()),
            "the unsaved summary holds the note open"
        );
        note.update(cx, |note, cx| note.keep_this_version(cx));
        settle(cx, |cx| {
            stored_body(&runtime, "first").contains("Mine")
                && !note.read_with(cx, |note, cx| note.has_unsaved_summary(cx))
        });
        assert_eq!(stored_body(&runtime, &fixture.open.summary.id.0), memo);
    }

    /// A summary saved after a header rename keeps the new title, whatever title its first
    /// line still shows.
    #[gpui::test]
    fn a_summary_save_after_a_header_rename_keeps_the_new_title(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;

        let (fixture, cx) = summary_fixture(cx, "Old", &["summary"]);
        let note = fixture.note.clone();
        let title = |cx: &mut gpui::VisualTestContext| {
            note.read_with(cx, |note, _| {
                note.current.as_ref().unwrap().summary.title.to_string()
            })
        };
        note.update_in(cx, |note, window, cx| {
            note.title.update(cx, |title, cx| {
                title.replace_text_in_range(Some(0..3), "New", window, cx);
            });
            note.rename(cx);
        });
        settle(cx, |cx| title(cx) == "New");
        let editor = summary_editor(&note, "summary", cx);
        edit_summary(&editor, summary_body("Old", "Edited"), cx);
        settle(cx, |cx| {
            stored_body(&fixture.runtime, "summary").contains("Edited")
                && !editor.read_with(cx, |editor, _| editor.is_dirty())
        });
        cx.run_until_parked();
        assert_eq!(title(cx), "New");
        // Editing the first line itself still names the note.
        edit_summary(&editor, summary_body("Newest", "Edited"), cx);
        settle(cx, |cx| title(cx) == "Newest");
    }

    /// Summary editors use the memo's attachment service, so local images resolve, and
    /// their links, mentions and chips are routed.
    #[gpui::test]
    fn summary_editors_share_the_memo_attachments_and_route_their_links(
        cx: &mut gpui::TestAppContext,
    ) {
        let (fixture, cx) = summary_fixture(cx, "Sync", &["summary"]);
        let note = fixture.note.clone();
        let session = fixture.open.summary.id.clone();
        let init = EditorInit {
            session_id: session.clone(),
            document: fixture.open.note.clone().unwrap(),
            return_focus: cx.update(|_, cx| cx.focus_handle()),
        };
        let runtime = fixture.runtime.clone();
        let vault = fixture._directory.path().join("vault");
        let memo = cx.update(|window, cx| {
            cx.new(|cx| {
                let mut memo = EditorPane::new(LaneContext { runtime }, init, window, cx);
                memo.configure_attachments(vault, cx);
                memo
            })
        });
        note.update(cx, |note, cx| note.set_content(&session, memo.into(), cx));
        let summary = summary_editor(&note, "summary", cx);
        assert!(summary.read_with(cx, |summary, _| summary.attachment_service().is_some()));
        let mentioned = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let mentioned = mentioned.clone();
            cx.subscribe(&note, move |_, event: &EditorEvent, _| {
                if let EditorEvent::OpenLink(url) = event {
                    mentioned.borrow_mut().push(url.clone());
                }
            })
            .detach();
        });
        summary.update(cx, |_, cx| {
            cx.emit(EditorEvent::OpenLink("https://example.com".into()))
        });
        cx.run_until_parked();
        assert_eq!(mentioned.borrow().len(), 1);
    }

    #[test]
    fn untouched_summary_placeholders_hide_behind_real_summaries() {
        let placeholder = json!({"id":"p","kind":"summary","template_id":"","body":"","title":"Summary",
            "created_at":"t","updated_at":"t","generation_metadata_json":"{}"});
        let real = json!({"id":"r","kind":"summary","template_id":"","body":"{}","title":"",
            "created_at":"t","updated_at":"u","generation_metadata_json":"{}"});
        let session = SessionId("s".into());
        assert_eq!(
            summary_ids(&[placeholder.clone(), real], &session, false),
            [Arc::<str>::from("r")]
        );
        assert_eq!(
            summary_ids(&[placeholder], &session, false),
            [Arc::<str>::from("p")]
        );
        assert_eq!(
            summary_ids(&[], &session, true),
            [Arc::<str>::from("summary:s")]
        );
    }

    #[test]
    fn snapshot_has_content_checks_saved_body() {
        let session = SessionId("s".into());
        assert!(!snapshot_has_content(&DocumentSnapshot::unsaved_note(
            session.clone()
        )));
        let whitespace_pm = DocumentSnapshot {
            id: DocumentId("d1".into()),
            session_id: session.clone(),
            body_format: "prosemirror_json".into(),
            body: r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"   \n\t "}]}]}"#.into(),
            updated_at: "t".into(),
            observed_seq: None,
        };
        assert!(!snapshot_has_content(&whitespace_pm));
        let populated_pm = DocumentSnapshot {
            id: DocumentId("d2".into()),
            session_id: session.clone(),
            body_format: "prosemirror_json".into(),
            body: r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Hello"}]}]}"#.into(),
            updated_at: "t".into(),
            observed_seq: None,
        };
        assert!(snapshot_has_content(&populated_pm));
        let whitespace_md = DocumentSnapshot {
            id: DocumentId("d3".into()),
            session_id: session.clone(),
            body_format: "markdown".into(),
            body: "   \n ".into(),
            updated_at: "t".into(),
            observed_seq: None,
        };
        assert!(!snapshot_has_content(&whitespace_md));
        let populated_md = DocumentSnapshot {
            id: DocumentId("d4".into()),
            session_id: session,
            body_format: "markdown".into(),
            body: "# Notes".into(),
            updated_at: "t".into(),
            observed_seq: None,
        };
        assert!(snapshot_has_content(&populated_md));
    }

    #[gpui::test]
    fn summary_completion_invalidates_only_completed_clean_editor_and_preserves_locks(
        cx: &mut gpui::TestAppContext,
    ) {
        let (fixture, cx) = summary_fixture(cx, "Sync", &["first", "second"]);
        let (note, runtime) = (fixture.note.clone(), fixture.runtime.clone());
        let first_doc = DocumentId("first".into());
        let second_doc = DocumentId("second".into());

        let first_editor = summary_editor(&note, "first", cx);
        let first_id = first_editor.entity_id();

        note.update(cx, |note, cx| {
            note.select_tab(NoteTab::Summary("second".into()), cx)
        });
        settle(cx, |cx| {
            note.read_with(cx, |note, _| note.summary_editors.contains_key(&second_doc))
        });
        let second_editor = summary_editor(&note, "second", cx);
        let second_id = second_editor.entity_id();

        // Edit and autosave the second summary so it is clean with live undo history.
        edit_summary(&second_editor, summary_body("Sync", "Saved decision"), cx);
        settle(cx, |cx| {
            stored_body(&runtime, "second").contains("Saved decision")
                && !second_editor.read_with(cx, |editor, _| editor.is_dirty())
        });

        // Pause writers as `pause_writers` does while displaying the clean second summary.
        note.update(cx, |note, cx| {
            let _ = note.flush_summaries(true, cx);
        });
        assert!(first_editor.read_with(cx, |editor, _| editor.is_read_only()));
        assert!(second_editor.read_with(cx, |editor, _| editor.is_read_only()));

        // Completing the first summary evicts only its clean editor, leaving the second intact.
        let session = fixture.open.summary.id.clone();
        cx.update(|_, cx| {
            SummaryJobs::global(cx).update(cx, |_, cx| {
                cx.emit(SummaryEvent::Completed {
                    session: session.clone(),
                    document: first_doc.clone(),
                    title: "Sync".into(),
                });
            });
        });
        cx.run_until_parked();

        assert!(
            !note.read_with(cx, |note, _| note.summary_editors.contains_key(&first_doc)),
            "completed clean summary editor should be evicted so it reloads fresh"
        );
        let kept_second = summary_editor(&note, "second", cx);
        assert_eq!(
            kept_second.entity_id(),
            second_id,
            "unrelated clean summary editor must stay intact"
        );
        assert!(
            kept_second.read_with(cx, |editor, _| editor.is_read_only()),
            "unrelated clean summary editor must remain locked while writers are paused"
        );

        // Recreating the completed summary while writers remain paused also starts read-only.
        note.update(cx, |note, cx| {
            note.select_tab(NoteTab::Summary("first".into()), cx)
        });
        settle(cx, |cx| {
            note.read_with(cx, |note, _| note.summary_editors.contains_key(&first_doc))
        });
        let reopened_first = summary_editor(&note, "first", cx);
        assert_ne!(reopened_first.entity_id(), first_id);
        assert!(
            reopened_first.read_with(cx, |editor, _| editor.is_read_only()),
            "recreated summary editor must inherit active pause lock"
        );

        // Resuming unlocks both editors and undo still reverses the saved edit on the second tab.
        note.update(cx, |note, cx| {
            note.resume_summaries(cx);
            note.select_tab(NoteTab::Summary("second".into()), cx);
        });
        cx.run_until_parked();
        assert!(!reopened_first.read_with(cx, |editor, _| editor.is_read_only()));
        assert!(!kept_second.read_with(cx, |editor, _| editor.is_read_only()));

        cx.update(|window, cx| {
            kept_second.focus_handle(cx).focus(window, cx);
        });
        cx.simulate_keystrokes("secondary-z");
        settle(cx, |cx| {
            stored_body(&runtime, "second").contains("Body")
                && !kept_second.read_with(cx, |editor, _| editor.is_dirty())
        });

        // A dirty editor for the completed document is preserved instead of discarded.
        note.update(cx, |note, cx| {
            note.select_tab(NoteTab::Summary("first".into()), cx)
        });
        edit_summary(&reopened_first, summary_body("Sync", "Local draft"), cx);
        let dirty_first_id = reopened_first.entity_id();
        cx.update(|_, cx| {
            SummaryJobs::global(cx).update(cx, |_, cx| {
                cx.emit(SummaryEvent::Completed {
                    session,
                    document: first_doc.clone(),
                    title: "Sync".into(),
                });
            });
        });
        cx.run_until_parked();
        let kept_first = summary_editor(&note, "first", cx);
        assert_eq!(kept_first.entity_id(), dirty_first_id);
        assert!(kept_first.read_with(cx, |editor, _| editor.is_dirty()));
    }

    /// Assistive technology reaches every More menu row, including those past the bottom of a
    /// short window, where a pointer press at the row's center lands outside the window.
    #[test]
    fn more_menu_rows_answer_the_accessibility_press() {
        use gpui::Role;

        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let open = futures::executor::block_on(
            runtime
                .create_note("Design critique".into())
                .unwrap()
                .receive(),
        )
        .unwrap();
        let session = open.summary.id.clone();
        let level = std::rc::Rc::new(FakeLevel(std::cell::Cell::new(false)));
        let view_runtime = runtime.clone();
        let setup_level = level.clone();
        let window = crate::ui::a11y::TestA11yWindow::open(
            gpui::size(px(900.), px(200.)),
            move |cx| {
                cx.set_global(crate::i18n::LocaleState::new("en"));
                cx.set_global(crate::platform::window_level::WindowLevels(setup_level));
            },
            move |window, cx| {
                let mut note = NoteView::new(view_runtime, window, cx);
                note.open(session, cx);
                note
            },
        );
        let open_menu = || {
            let mut more = None;
            for _ in 0..12_000 {
                more = window
                    .draw_tree()
                    .try_find(Role::Button, "More")
                    .map(|node| node.id);
                if more.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            window.press(more.expect("the note shows its More button"));
            assert!(window.update_view(|note, _, _| note.menu));
            window.draw_tree()
        };
        let tree = open_menu();
        window.press(tree.find(Role::MenuItemCheckBox, "Always on top").id);
        assert!(level.0.get(), "Always on top was not pressed");
        let tree = window.draw_tree();
        window.press(tree.find(Role::MenuItem, "Delete").id);
        assert!(
            window.update_view(|note, _, _| !note.menu),
            "Delete was not pressed"
        );
        let tree = open_menu();
        window.press(tree.find(Role::MenuItem, "Export").id);
        assert!(window.update_view(|note, _, _| !note.menu && note.export.is_some()));
        drop(window);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    /// A start that fails or goes live while the view shows another note leaves no
    /// "Starting…" waiting for when that note comes back.
    #[test]
    fn starting_ends_for_a_note_the_view_moved_away_from() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let create = |title: &str| {
            futures::executor::block_on(runtime.create_note(title.into()).unwrap().receive())
                .unwrap()
        };
        let (first, second, third) = (create("First"), create("Second"), create("Third"));
        let level = std::rc::Rc::new(FakeLevel(std::cell::Cell::new(false)));
        let view_runtime = runtime.clone();
        let window = crate::ui::a11y::TestA11yWindow::open(
            gpui::size(px(900.), px(600.)),
            move |cx| {
                cx.set_global(crate::i18n::LocaleState::new("en"));
                cx.set_global(crate::platform::window_level::WindowLevels(level));
            },
            move |window, cx| NoteView::new(view_runtime, window, cx),
        );
        window.update_view(move |note, _, cx| {
            let failed = first.summary.id.clone();
            note.show(first, cx);
            note.mark_starting(failed.clone(), cx);
            let live = second.summary.id.clone();
            note.show(second, cx);
            let error = desktop_runtime::ServiceError::Failed("Microphone unavailable".into());
            assert!(!note.start_failed(&failed, &error, cx));
            assert!(note.starting.is_none(), "a failed start kept Starting…");

            note.mark_starting(live.clone(), cx);
            note.show(third, cx);
            LiveState::install(cx).update(cx, |state, cx| {
                state.set(
                    Some(crate::meeting::live::LiveMeeting::new(
                        live,
                        SessionMode::Active,
                    )),
                    cx,
                )
            });
            note.live_changed(cx);
            assert!(
                note.starting.is_none(),
                "a start that went live kept Starting…"
            );
        });
        drop(window);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    /// While recording, the note header shows Pause beside Stop; pausing swaps Pause for the
    /// primary Resume button and keeps Stop beside it.
    #[test]
    fn recording_header_shows_pause_beside_stop_and_swaps_to_resume_while_paused() {
        use crate::meeting::{MeetingServices, capture::CaptureService, playback::Playback};
        use gpui::Role;

        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let open = futures::executor::block_on(
            runtime
                .create_note("Design critique".into())
                .unwrap()
                .receive(),
        )
        .unwrap();
        let session = open.summary.id.clone();
        let setup_session = session.clone();
        let paused_session = session.clone();
        let view_session = session.clone();
        let view_runtime = runtime.clone();
        let (capture, pause_requests) = CaptureService::pause_test_stub();
        let services = MeetingServices {
            capture,
            playback: Playback::spawn().unwrap(),
            vault: std::path::PathBuf::new(),
        };
        let level = std::rc::Rc::new(FakeLevel(std::cell::Cell::new(false)));
        let window = crate::ui::a11y::TestA11yWindow::open(
            gpui::size(px(900.), px(600.)),
            move |cx| {
                cx.set_global(crate::i18n::LocaleState::new("en"));
                cx.set_global(crate::platform::window_level::WindowLevels(level));
                cx.set_global(services);
                let live = LiveState::install(cx);
                live.update(cx, |state, cx| {
                    state.set(
                        Some(crate::meeting::live::LiveMeeting::new(
                            setup_session,
                            SessionMode::Active,
                        )),
                        cx,
                    );
                });
            },
            move |window, cx| {
                let mut note = NoteView::new(view_runtime, window, cx);
                note.open(view_session, cx);
                note
            },
        );
        let buttons = || {
            window
                .draw_tree()
                .all()
                .into_iter()
                .filter(|node| node.role() == Role::Button)
                .map(|node| node.label().to_owned())
                .collect::<Vec<_>>()
        };
        let wait_for = |label: &str| {
            let mut found = None;
            for _ in 0..12_000 {
                let buttons = buttons();
                if buttons.iter().any(|button| button == label) {
                    found = Some(buttons);
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            found.unwrap_or_else(|| panic!("the note shows its {label} button"))
        };
        let press = |label: &str| {
            let id = window.draw_tree().find(Role::Button, label).id;
            window.press(id);
        };
        let note_message = || window.update_view(|note, _, _| note.message.clone());
        let wait_for_message = |expected: &str| {
            for _ in 0..12_000 {
                if note_message() == expected {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!(
                "note message is {:?}, expected {expected:?}",
                note_message()
            );
        };
        let wait_until_idle = || {
            for _ in 0..12_000 {
                if !window.update_view(|note, _, _| note.pause_pending) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("pause request stayed pending");
        };

        let header = wait_for("Pause");
        let pause = header
            .iter()
            .position(|label| label == "Pause")
            .expect("Pause button");
        let stop = header
            .iter()
            .position(|label| label == "Stop")
            .expect("Stop button");
        assert_eq!(stop, pause + 1, "Pause sits beside Stop: {header:?}");
        assert!(!header.iter().any(|label| label == "Resume"));

        press("Pause");
        let (paused, reply) = pause_requests
            .recv_timeout(Duration::from_secs(60))
            .expect("Pause sends set_paused(true)");
        assert!(paused);
        press("Pause");
        assert!(
            pause_requests
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "a second press while a pause is pending sends nothing"
        );
        let conflict = desktop_runtime::ServiceError::Conflict;
        let conflict_text = conflict.to_string();
        reply.send(Err(conflict)).expect("pause reply");
        wait_until_idle();
        wait_for_message(&conflict_text);

        press("Pause");
        let (paused, reply) = pause_requests
            .recv_timeout(Duration::from_secs(60))
            .expect("Pause retries set_paused(true)");
        assert!(paused);
        reply.send(Ok(())).expect("pause reply");
        wait_until_idle();
        assert_eq!(note_message(), "");

        window.update_view(move |_, _, cx| {
            let live = LiveState::global(cx).expect("live state");
            let mut meeting =
                crate::meeting::live::LiveMeeting::new(paused_session, SessionMode::Active);
            meeting.paused = true;
            live.update(cx, |state, cx| state.set(Some(meeting), cx));
        });
        let header = wait_for("Resume");
        let resume = header
            .iter()
            .position(|label| label == "Resume")
            .expect("Resume button");
        let stop = header
            .iter()
            .position(|label| label == "Stop")
            .expect("Stop button");
        assert_eq!(stop, resume + 1, "Resume sits beside Stop: {header:?}");
        assert!(
            !header.iter().any(|label| label == "Pause"),
            "Pause is replaced while paused: {header:?}"
        );

        press("Resume");
        let (paused, reply) = pause_requests
            .recv_timeout(Duration::from_secs(60))
            .expect("Resume sends set_paused(false)");
        assert!(!paused);
        let busy = desktop_runtime::ServiceError::Busy;
        let busy_text = busy.to_string();
        reply.send(Err(busy)).expect("resume reply");
        wait_until_idle();
        wait_for_message(&busy_text);

        press("Resume");
        let (paused, reply) = pause_requests
            .recv_timeout(Duration::from_secs(60))
            .expect("Resume retries set_paused(false)");
        assert!(!paused);
        reply.send(Ok(())).expect("resume reply");
        wait_until_idle();
        assert_eq!(note_message(), "");

        drop(window);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    /// Clean notes renaming the open note shows the new title, and the next rename saves.
    #[gpui::test]
    fn clean_notes_rename_shows_and_a_later_rename_saves(cx: &mut gpui::TestAppContext) {
        let (fixture, cx) = summary_fixture(cx, "Sync", &["summary"]);
        let note = fixture.note.clone();
        let session = fixture.open.summary.id.clone();
        // What clean notes does: a new title and a new revision.
        execute(
            &fixture.runtime,
            "UPDATE sessions SET title = 'Weekly sync',
               updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 second') WHERE id = ?",
            vec![json!(session)],
        );
        cx.update(|_, cx| {
            SummaryJobs::global(cx).update(cx, |_, cx| {
                cx.emit(SummaryEvent::Completed {
                    session: session.clone(),
                    document: DocumentId("summary".into()),
                    title: "Weekly sync".into(),
                });
            });
        });
        settle(cx, |cx| {
            note.read_with(cx, |note, cx| {
                note.current.as_ref().unwrap().summary.title.as_ref() == "Weekly sync"
                    && note.title.read(cx).buffer.text.as_str() == "Weekly sync"
            })
        });
        note.update(cx, |note, cx| {
            note.title
                .update(cx, |title, cx| title.set_text("Final".into(), cx));
            note.rename(cx);
        });
        settle(cx, |cx| note.read_with(cx, |note, _| !note.busy));
        note.read_with(cx, |note, _| {
            assert!(note.message.is_empty(), "{}", note.message)
        });
        let stored = execute(
            &fixture.runtime,
            "SELECT title FROM sessions WHERE id = ?",
            vec![json!(session)],
        );
        assert_eq!(stored[0]["title"], "Final");
    }

    /// A note keeps its skeleton until its details arrive instead of flashing an empty body; a
    /// note with no content shows its body at once so its memo editor can take focus.
    #[gpui::test]
    fn an_opening_note_shows_the_skeleton_until_its_details_arrive(cx: &mut gpui::TestAppContext) {
        let (fixture, cx) = summary_fixture(cx, "Sync", &["summary"]);
        let note = fixture.note.clone();
        let mut empty = fixture.open.clone();
        empty.summary.has_content = false;
        note.update(cx, |note, cx| note.show(empty, cx));
        assert!(note.read_with(cx, |note, _| !note.details_pending()));
        let mut open = fixture.open.clone();
        open.summary.has_content = true;
        note.update(cx, |note, cx| note.show(open, cx));
        assert!(note.read_with(cx, |note, _| note.details_pending()));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("summary-editor").is_none());
        settle(cx, |cx| {
            !note.read_with(cx, |note, _| note.details_pending())
                && cx.debug_bounds("summary-editor").is_some()
        });
        // Details that find no row end the wait too.
        let mut missing = fixture.open.clone();
        missing.summary.id = SessionId("missing".into());
        missing.summary.has_content = true;
        note.update(cx, |note, cx| note.show(missing, cx));
        settle(cx, |cx| {
            !note.read_with(cx, |note, _| note.details_pending())
        });
    }
}
