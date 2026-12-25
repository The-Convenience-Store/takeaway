use std::{collections::HashSet, sync::Arc};

use crate::ui::a11y::Accessible;
use chrono::{Datelike, Utc};
use chrono_tz::Tz;
use desktop_runtime::{LibraryPage, SessionId};
use gpui::{
    Context, EventEmitter, FocusHandle, ListAlignment, ListOffset, ListState, Pixels, Render,
    Window, div, list, prelude::*, px, svg,
};

pub(super) use super::timeline::folder_label;
use super::timeline::{
    self, EventWindow, Grouping, Row, Source, Timeline, View, local_time, timestamp,
};
use crate::meeting::{
    live::{LiveState, SessionMode},
    widgets::{dancing_sticks, spinner as spinner_icon},
};
use crate::ui::theme::{Theme, radius, theme};

const HEADING_HEIGHT: f32 = 28.;
const NOTE_ROW_HEIGHT: f32 = 54.;
/// More new rows than this replace the list with height estimates instead of splicing them in.
const BULK_ROWS: usize = 64;

pub struct LibraryView {
    page: Arc<LibraryPage>,
    // The initial empty page is a placeholder until the first successful read.
    has_loaded: bool,
    events: EventWindow,
    view: View,
    timeline: Timeline,
    keys: Vec<RowKey>,
    selection: Selection,
    active: Option<SessionId>,
    recording: HashSet<SessionId>,
    /// The calendar event whose note is being created or found.
    opening: Option<Arc<str>>,
    scroll: ListState,
    focus: FocusHandle,
    menu: Option<NoteMenu>,
    menu_index: usize,
    use_24_hour_time: bool,
    timezone: Option<Tz>,
    show_folder: bool,
    show_tags: bool,
    /// A row `scroll_row_to` anchored at the top, centred once its neighbours are measured.
    /// The row being centred and the frame of the move: 0 jumps, 1 centres, 2 snaps.
    centring: Option<(usize, f32, u8)>,
    /// The open note's row has not loaded yet; reveal it when it does.
    reveal_active: bool,
    now_hovered: bool,
    _locale_subscription: gpui::Subscription,
}

#[derive(Clone)]
struct NoteMenu {
    position: gpui::Point<gpui::Pixels>,
    ids: Arc<[SessionId]>,
    bulk: bool,
    /// An event row's tracking id and series, for its delete menu.
    event: Option<(Arc<str>, Arc<str>)>,
    /// The note's Lock / Unlock Note label, when device authentication is available.
    lock: Option<&'static str>,
}

impl NoteMenu {
    fn labels(&self, cx: &gpui::App) -> Vec<String> {
        if let Some((_, series)) = &self.event {
            return super::timeline::event_menu_labels_for(
                !series.is_empty(),
                crate::i18n::current_locale(cx),
            );
        }
        if self.bulk {
            let count = self.ids.len().to_string();
            vec![crate::i18n::tf(
                "Delete selected ({sessionCount})",
                &[("sessionCount", count.as_str())],
                cx,
            )]
        } else {
            vec![
                crate::i18n::t("Open in new window", cx).to_owned(),
                if cfg!(target_os = "macos") {
                    crate::i18n::t("Show in Finder", cx)
                } else {
                    crate::i18n::t("Show in folder", cx)
                }
                .to_owned(),
            ]
            .into_iter()
            .chain(self.lock.map(String::from))
            .chain([crate::i18n::t("Delete note", cx).to_owned()])
            .collect()
        }
    }
}

#[derive(Clone)]
pub enum OpenNote {
    Current(SessionId),
    Window(SessionId),
    Reveal(SessionId),
    /// Deletes at once with an Undo toast.
    Delete(Arc<[SessionId]>),
    /// A multi-selection's delete, which asks first.
    DeleteSelected(Arc<[SessionId]>),
    /// Files notes into `folder` ("" takes them out); `create` makes the folder first.
    Move {
        ids: Arc<[SessionId]>,
        folder: Arc<str>,
        create: bool,
    },
    /// A calendar event without a note yet; the workspace creates or finds its note.
    Event(Arc<str>),
    /// Hide a calendar event or its recurring series.
    Ignore(takeaway_db_app::IgnoredCalendarItemKind, Arc<str>),
    /// The live item's stop control.
    StopListening,
}
impl EventEmitter<OpenNote> for LibraryView {}

#[derive(Default)]
struct Selection {
    ids: HashSet<SessionId>,
    anchor: Option<SessionId>,
    cursor: Option<SessionId>,
}

impl Selection {
    fn click(&mut self, id: SessionId, visible: &[SessionId], additive: bool, range: bool) {
        self.cursor = Some(id.clone());
        if range
            && let Some(from) = self
                .anchor
                .as_ref()
                .and_then(|anchor| visible.iter().position(|id| id == anchor))
            && let Some(to) = visible.iter().position(|item| item == &id)
        {
            if !additive {
                self.ids.clear();
            }
            self.ids
                .extend(visible[from.min(to)..=from.max(to)].iter().cloned());
            return;
        }
        if additive {
            if !self.ids.remove(&id) {
                self.ids.insert(id.clone());
            }
        } else {
            self.ids.clear();
            if range {
                self.ids.insert(id.clone());
            }
        }
        self.anchor = Some(id);
    }

    /// The row the keyboard is on, which Enter opens.
    fn current(&self) -> Option<&SessionId> {
        self.cursor.as_ref().or(self.anchor.as_ref())
    }
}

/// Stable row identity, so a new note or a passing minute does not reset the scroll.
#[derive(Clone, PartialEq)]
enum RowKey {
    Heading(Arc<str>),
    Session(SessionId),
    Event(Arc<str>),
    Now(u32, u32),
}

fn row_keys(timeline: &Timeline, page: &LibraryPage, events: &EventWindow) -> Vec<RowKey> {
    timeline
        .rows
        .iter()
        .map(|row| match row {
            Row::Heading { label, .. } => RowKey::Heading(label.clone()),
            Row::Now { above, below } => RowKey::Now(*above as u32, *below as u32),
            Row::Item { item, .. } => match timeline.items[*item].source {
                Source::Session(index) => RowKey::Session(page.items[index].id.clone()),
                Source::Event(index) => RowKey::Event(events.events[index].id.clone()),
            },
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Visibility {
    Above,
    Visible,
    Below,
}

impl LibraryView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let scroll = ListState::new(0, ListAlignment::Top, px(256.));
        let entity = cx.entity().downgrade();
        // Chips, the sticky heading and the fade depend on the scroll position.
        scroll.set_scroll_handler(move |_, _, cx| {
            let _ = entity.update(cx, |this, cx| {
                this.now_hovered = false;
                cx.notify();
            });
        });
        let locale_subscription =
            cx.observe_global::<crate::i18n::LocaleState>(|this, cx| this.rebuild(true, cx));
        Self {
            page: Arc::new(LibraryPage {
                items: Arc::from([]),
                offset: 0,
                has_more: false,
            }),
            has_loaded: false,
            events: EventWindow::default(),
            view: View::default(),
            timeline: Timeline::default(),
            keys: Vec::new(),
            selection: Selection::default(),
            active: None,
            recording: HashSet::new(),
            opening: None,
            scroll,
            focus: cx.focus_handle(),
            menu: None,
            menu_index: 0,
            use_24_hour_time: false,
            timezone: None,
            show_folder: true,
            show_tags: false,
            centring: None,
            reveal_active: false,
            now_hovered: false,
            _locale_subscription: locale_subscription,
        }
    }

    pub fn set_clock(
        &mut self,
        use_24_hour_time: bool,
        timezone: Option<Tz>,
        cx: &mut Context<Self>,
    ) {
        if (self.use_24_hour_time, self.timezone) != (use_24_hour_time, timezone) {
            self.use_24_hour_time = use_24_hour_time;
            self.timezone = timezone;
            self.rebuild(false, cx);
        }
    }

    pub fn set_metadata(&mut self, show_folder: bool, show_tags: bool, cx: &mut Context<Self>) {
        if (self.show_folder, self.show_tags) != (show_folder, show_tags) {
            self.show_folder = show_folder;
            self.show_tags = show_tags;
            self.scroll.remeasure_items(0..self.keys.len());
            cx.notify();
        }
    }

    pub fn view(&self) -> View {
        self.view
    }

    pub fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            self.timeline = Timeline::default();
            self.rebuild(false, cx);
        }
    }

    pub fn set_page(&mut self, page: Arc<LibraryPage>, cx: &mut Context<Self>) {
        self.selection
            .ids
            .retain(|id| page.items.iter().any(|item| &item.id == id));
        if page.offset != self.page.offset {
            self.timeline = Timeline::default();
        }
        self.page = page;
        self.has_loaded = true;
        self.rebuild(true, cx);
    }

    pub fn set_events(&mut self, events: EventWindow, cx: &mut Context<Self>) {
        if self.events != events {
            self.events = events;
            self.rebuild(false, cx);
        }
    }

    /// Re-derives time-dependent rows and returns when to call again.
    pub fn tick(&mut self, cx: &mut Context<Self>) -> std::time::Duration {
        self.rebuild(false, cx);
        self.timeline.next_refresh()
    }

    /// The meeting the collapsed sidebar badge points at, unless it is the open note.
    /// Upcoming events, with the clock settings to show them in.
    pub fn upcoming_events(&self) -> (Arc<[super::timeline::TimelineEvent]>, bool, Option<Tz>) {
        (
            self.events.events.clone(),
            self.use_24_hour_time,
            self.timezone,
        )
    }

    pub(super) fn has_loaded(&self) -> bool {
        self.has_loaded
    }

    /// Nothing to list: no notes and no meetings, with the default sort and grouping.
    pub fn is_empty(&self) -> bool {
        self.timeline.items.is_empty() && self.view == View::default()
    }

    fn rebuild(&mut self, remeasure: bool, cx: &mut Context<Self>) {
        // Coming up lists the meetings, so the list keeps to notes.
        let events = EventWindow {
            events: Arc::from([]),
            later: self.events.later,
        };
        let active = self.active.as_ref();
        let recording = &self.recording;
        let timeline = timeline::build_for_locale(
            &self.page.items,
            &events,
            self.view,
            Utc::now(),
            self.timezone,
            crate::i18n::current_locale(cx),
            |id| active == Some(id) || recording.contains(id),
        );
        let keys = row_keys(&timeline, &self.page, &events);
        let old = &self.keys;
        let prefix = old.iter().zip(&keys).take_while(|(a, b)| a == b).count();
        let suffix = old[prefix..]
            .iter()
            .rev()
            .zip(keys[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let (replaced, inserted) = (prefix..old.len() - suffix, keys.len() - prefix - suffix);
        if self.timeline.rows.is_empty() || inserted > BULK_ROWS {
            // GPUI counts a row it hasn't drawn as zero height and stops each scroll at the
            // drawn rows, so one multi-notch wheel event moved about a screen. Rows that arrive
            // in bulk get an estimated height instead, and the top row stays where it was.
            let top = self.scroll.logical_scroll_top();
            self.scroll
                .reset_with_uniform_height(keys.len(), px(NOTE_ROW_HEIGHT));
            if !old.is_empty() {
                self.scroll.scroll_to(if top.item_ix < replaced.start {
                    top
                } else if top.item_ix >= replaced.end {
                    ListOffset {
                        item_ix: top.item_ix - replaced.len() + inserted,
                        ..top
                    }
                } else {
                    ListOffset {
                        item_ix: replaced.start,
                        offset_in_item: px(0.),
                    }
                });
            }
        } else {
            // Splice only the rows that changed, so refreshes keep the scroll position.
            if !replaced.is_empty() || inserted > 0 {
                self.scroll.splice(replaced, inserted);
            }
            if remeasure {
                self.scroll.remeasure_items(0..keys.len());
            }
        }
        self.keys = keys;
        self.timeline = timeline;
        if self.reveal_active {
            self.reveal_active_row();
        }
        cx.notify();
    }

    pub fn set_active(&mut self, active: Option<SessionId>, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            self.reveal_active = self.active.is_some();
            self.rebuild(false, cx);
        }
    }

    fn reveal_active_row(&mut self) {
        if let Some(row) = self.active.as_ref().and_then(|id| {
            self.keys
                .iter()
                .position(|key| matches!(key, RowKey::Session(row) if row == id))
        }) {
            self.reveal_active = false;
            self.reveal_row(row);
        }
    }

    /// Only a row outside, or within 12px of an edge
    /// of, the viewport moves, and it lands centred a little above the middle.
    fn reveal_row(&mut self, row: usize) {
        let viewport = self.scroll.viewport_bounds();
        let margin = px(12.);
        // A row under the pinned heading is hidden, not visible.
        let top = margin.max(self.covered());
        let visible = self.scroll.bounds_for_item(row).is_some_and(|item| {
            item.top() >= viewport.top() + top && item.bottom() <= viewport.bottom() - margin
        });
        if !visible {
            self.scroll_row_to(row, 0.45);
        }
    }

    pub fn opening(&self) -> bool {
        self.opening.is_some()
    }

    pub fn set_opening(&mut self, event: Option<Arc<str>>, cx: &mut Context<Self>) {
        if self.opening != event {
            self.opening = event;
            cx.notify();
        }
    }

    pub fn set_recording(&mut self, id: SessionId, active: bool, cx: &mut Context<Self>) {
        let changed = if active {
            self.recording.insert(id)
        } else {
            self.recording.remove(&id)
        };
        if changed {
            self.rebuild(false, cx);
        }
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if !self.selection.ids.is_empty() {
            self.selection = Selection::default();
            cx.notify();
        }
    }

    fn menu_action(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        if let Some((tracking, series)) = menu.event {
            use takeaway_db_app::IgnoredCalendarItemKind;
            match index {
                0 => cx.emit(OpenNote::Ignore(IgnoredCalendarItemKind::Events, tracking)),
                1 => cx.emit(OpenNote::Ignore(IgnoredCalendarItemKind::Series, series)),
                _ => {}
            }
        } else if !menu.ids.is_empty() {
            match (menu.bulk, index) {
                (false, 0) => cx.emit(OpenNote::Window(menu.ids[0].clone())),
                (false, 1) => cx.emit(OpenNote::Reveal(menu.ids[0].clone())),
                (false, 2) if menu.lock.is_some() => {
                    super::note_lock::toggle_from_menu(menu.ids[0].clone(), cx)
                }
                (false, 2 | 3) => cx.emit(OpenNote::Delete(menu.ids)),
                (true, 0) => cx.emit(OpenNote::DeleteSelected(menu.ids)),
                _ => {}
            }
        }
        cx.notify();
    }

    fn selected_ids(&self) -> Arc<[SessionId]> {
        self.visible_sessions()
            .into_iter()
            .filter(|id| self.selection.ids.contains(id))
            .collect()
    }

    /// Session ids in timeline order, for keyboard and range selection.
    fn visible_sessions(&self) -> Vec<SessionId> {
        self.timeline
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Item { item, .. } => match self.timeline.items[*item].source {
                    Source::Session(index) => Some(self.page.items[index].id.clone()),
                    Source::Event(_) => None,
                },
                _ => None,
            })
            .collect()
    }

    fn visibility(&self, row: usize) -> Visibility {
        let viewport = self.scroll.viewport_bounds();
        if viewport.size.height <= px(0.) {
            return Visibility::Visible;
        }
        if row < self.scroll.logical_scroll_top().item_ix {
            return Visibility::Above;
        }
        match self.scroll.bounds_for_item(row) {
            Some(bounds) if bounds.bottom() <= viewport.top() => Visibility::Above,
            Some(bounds) if bounds.top() >= viewport.bottom() => Visibility::Below,
            Some(_) => Visibility::Visible,
            None => Visibility::Below,
        }
    }

    /// Scrolls a row so its middle sits at `ratio` of the viewport height.
    /// Puts `row`'s centre at `ratio` of the viewport height. Rows the list has not laid out
    /// yet have no height, so the row is anchored first and centred on the next frame, after
    /// the anchored layout measured it and the rows above it.
    fn scroll_row_to(&mut self, row: usize, ratio: f32) {
        self.scroll.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
        self.centring = Some((row, ratio, 0));
    }

    fn centre_row(&mut self, window: &mut Window) {
        match self.centring.take() {
            Some((row, ratio, 0)) => {
                self.centring = Some((row, ratio, 1));
                window.request_animation_frame();
            }
            // Measured from where the row landed: near the end the list clamps the anchor, so
            // the row is not necessarily at the top.
            Some((row, ratio, 1)) => {
                if let Some(bounds) = self.scroll.bounds_for_item(row) {
                    let viewport = self.scroll.viewport_bounds();
                    self.scroll.scroll_by(
                        bounds.top() + bounds.size.height * 0.5
                            - viewport.top()
                            - viewport.size.height * ratio,
                    );
                }
                self.centring = Some((row, ratio, 2));
                window.request_animation_frame();
            }
            Some(_) => self.snap_under_heading(),
            None => {}
        }
    }

    /// How far down the pinned heading covers the list.
    fn covered(&self) -> Pixels {
        // Only the height is read; the colours do not matter.
        self.sticky_heading(Theme::light())
            .map_or(px(0.), |(_, height)| height)
    }

    /// Scrolls back the note cut by the pinned heading's edge, so a jump never lands with a
    /// row half hidden under it.
    fn snap_under_heading(&self) {
        let edge = self.scroll.viewport_bounds().top() + self.covered();
        let first = self.scroll.logical_scroll_top().item_ix;
        let cut = (first..first + 4).find_map(|ix| {
            let bounds = self.scroll.bounds_for_item(ix)?;
            (matches!(self.timeline.rows.get(ix), Some(Row::Item { .. }))
                && bounds.top() < edge
                && bounds.bottom() > edge)
                .then_some(bounds.top() - edge)
        });
        if let Some(cut) = cut {
            self.scroll.scroll_by(cut);
        }
    }

    fn scroll_offset(&self) -> (Pixels, Pixels) {
        let offset = -self.scroll.scroll_px_offset_for_scrollbar().y;
        (offset, self.scroll.max_offset_for_scrollbar().y - offset)
    }

    fn render_row(
        &mut self,
        row: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = theme(window);
        let date_grouping = self.view.grouping == Grouping::Date;
        match self.timeline.rows.get(row).cloned() {
            None => div().into_any_element(),
            Some(Row::Heading { label, locale }) => heading(label.clone(), colors)
                .id(("timeline-heading", row))
                .a11y_heading(gpui::SharedString::from(label), 3)
                .when_some(locale, |heading, locale| heading.a11y_language(locale))
                .block_mouse_except_scroll()
                .into_any_element(),
            Some(Row::Now { above, below }) => div()
                .pt(px(above))
                .pb(px(below))
                .child(div().h(px(1.)).w_full())
                .into_any_element(),
            Some(Row::Item { item, .. }) => self.render_item(item, date_grouping, colors, cx),
        }
    }

    /// Overlay element for the red current-time line so the centered timestamp badge never
    /// clips behind the following bucket heading or item row.
    fn now_indicator(&self, colors: Theme, cx: &Context<Self>) -> Option<NowIndicatorLayer> {
        let live = self
            .page
            .items
            .iter()
            .any(|item| self.recording.contains(&item.id));
        if live {
            return None;
        }
        let row = self.timeline.now_row()?;
        let offset = match self.timeline.rows.get(row)? {
            Row::Now { above, .. } => NowOffset::Above(*above),
            Row::Item {
                indicator: Some(position),
                ..
            } => NowOffset::Ratio(*position),
            _ => return None,
        };
        Some(NowIndicatorLayer {
            scroll: self.scroll.clone(),
            row,
            offset,
            element: Some(self.now_line_element(colors, cx)),
        })
    }

    /// The accent current-time line and centered badge.
    fn now_line_element(&self, colors: Theme, cx: &Context<Self>) -> gpui::AnyElement {
        let label = self.timeline.now.map(|now| {
            local_time(now, self.timezone)
                .format(if self.use_24_hour_time {
                    "%H:%M"
                } else {
                    "%-I:%M %p"
                })
                .to_string()
        });
        div()
            .id("current-time")
            .debug_selector(|| "timeline-current-time".into())
            .group("current-time")
            .relative()
            .w_full()
            .h(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.now_hovered != *hovered {
                    this.now_hovered = *hovered;
                    cx.notify();
                }
            }))
            // A quiet marker: a dot where now is and a faint line, so it doesn't read as a
            // divider between groups.
            .child(
                div()
                    .absolute()
                    .left(px(14.))
                    .right(px(10.))
                    .top(px(10.))
                    .h(px(1.))
                    .bg(colors.primary.opacity(0.3)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(10.))
                    .top(px(7.))
                    .size(px(7.))
                    .rounded(radius::ROUND)
                    .bg(colors.primary),
            )
            .when_some(label, |view, label| {
                view.child(
                    div()
                        .when(self.now_hovered, |badge| {
                            badge.debug_selector(|| "timeline-current-time-badge".into())
                        })
                        .rounded(radius::ROUND)
                        .border_1()
                        .border_color(colors.primary)
                        .bg(colors.primary)
                        .px_2()
                        .py(px(2.))
                        .font_features(crate::ui::theme::tabular_figures())
                        .text_size(px(11.))
                        .line_height(px(14.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.primary_foreground)
                        .opacity(if self.now_hovered { 1. } else { 0. })
                        .group_hover("current-time", |style| style.opacity(1.))
                        .child(label),
                )
            })
            .into_any_element()
    }

    fn render_item(
        &mut self,
        item: usize,
        date_grouping: bool,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let entry = self.timeline.items[item].clone();
        let now = self.timeline.now.unwrap_or_else(Utc::now);
        let today = local_time(now, self.timezone).date_naive();
        let time = entry
            .start
            .map(|start| {
                timestamp(
                    local_time(start, self.timezone),
                    entry.precision,
                    today.year(),
                    self.use_24_hour_time,
                )
            })
            .unwrap_or_default();
        let muted = entry.start.is_some_and(|start| start > now);
        let upcoming = self
            .timeline
            .upcoming
            .clone()
            .filter(|upcoming| upcoming.item == item);
        let event_opening = match entry.source {
            Source::Event(index) => self.opening.as_ref() == Some(&self.events.events[index].id),
            Source::Session(_) => false,
        };
        let event_ids = match entry.source {
            Source::Event(index) => Some(&self.events.events[index])
                .filter(|event| !event.tracking.is_empty())
                .map(|event| (event.tracking.clone(), event.series.clone())),
            Source::Session(_) => None,
        };
        let (id, title, folder, tags, session, who) = match entry.source {
            Source::Session(index) => {
                let session = &self.page.items[index];
                (
                    gpui::SharedString::from(session.id.0.clone()),
                    session.title.clone(),
                    if self.show_folder && date_grouping {
                        folder_label(&session.folder_path)
                    } else {
                        String::new()
                    },
                    if self.show_tags {
                        session.tag_line.clone()
                    } else {
                        Arc::default()
                    },
                    Some(session.id.clone()),
                    Some((session.participants.clone(), session.has_event)),
                )
            }
            Source::Event(index) => {
                let event = &self.events.events[index];
                (
                    gpui::SharedString::from(format!("event-{}", event.id)),
                    event.title.clone(),
                    String::new(),
                    Arc::default(),
                    None,
                    None,
                )
            }
        };
        // The first attendee's initials lead the row; a note glyph when nobody is known.
        let lead = who
            .as_ref()
            .and_then(|(participants, _)| participants.split('\u{1f}').next())
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned);
        let who = who.and_then(|(participants, has_event)| {
            super::home::attendees(&participants, has_event, crate::i18n::current_locale(cx))
        });
        let mode = session
            .as_ref()
            .map(|id| LiveState::mode(cx, id))
            .unwrap_or_default();
        // The app turns only an actively listening note red; finalizing shows a spinner.
        let live = match LiveState::global(cx) {
            Some(_) => mode == SessionMode::Active,
            None => session
                .as_ref()
                .is_some_and(|id| self.recording.contains(id)),
        };
        let amplitude = session
            .as_ref()
            .zip(LiveState::global(cx))
            .and_then(|(id, state)| state.read(cx).session(id).map(|live| live.amplitude))
            .unwrap_or_default()
            .max(0.25);
        let selected = session
            .as_ref()
            .is_some_and(|id| self.selection.ids.contains(id) || self.active.as_ref() == Some(id));
        let spinner = event_opening || !selected && !live && mode == SessionMode::Finalizing;
        // The row puts the lock before the spinner, inside the item's padding.
        let lock_glyph = session
            .as_ref()
            .and_then(|id| super::note_lock::glyph(id, colors.muted_foreground, cx));
        let lock_right = if live { 40. } else { 12. } + if spinner { 22. } else { 0. };
        let extra_rows = usize::from(!folder.is_empty()) + usize::from(!tags.is_empty());
        // The row is a `<button>` named by its visible text.
        let untitled = crate::i18n::t("Untitled", cx);
        let locked_note = crate::i18n::t("Locked note", cx);
        let label = [
            folder.as_str(),
            if title.is_empty() { untitled } else { &title },
            who.as_deref().unwrap_or_default(),
            &time,
            &tags,
            if lock_glyph.is_some() {
                locked_note
            } else {
                ""
            },
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
        let cursor = session.is_some() && self.selection.cursor == session;
        // The live note sits on a pale alert tint with ink text; its time and marks are red.
        let secondary = if live {
            colors.alert_foreground
        } else {
            colors.muted_foreground
        };
        let content = div()
            .id(id)
            .a11y_row(label, selected)
            .when(cursor, |view| view.aria_active_descendant())
            .w_full()
            .min_w_0()
            .h(px(NOTE_ROW_HEIGHT + 18. * extra_rows as f32))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .when(upcoming.is_some(), |view| view.pl_4())
            .when(live, |view| view.pr_10())
            .when(lock_glyph.is_some(), |view| view.pr(px(lock_right + 22.)))
            .cursor_pointer()
            .rounded(radius::LG)
            .overflow_hidden()
            .when(!selected && !live, |view| {
                view.hover(|style| style.bg(colors.accent.opacity(0.5)))
            })
            .when(selected, |view| view.bg(colors.accent))
            // The keyboard's row, highlighted without opening it.
            .when(cursor && !selected && !live, |view| {
                view.bg(colors.accent.opacity(0.5))
            })
            .when(live, |view| {
                view.bg(colors.alert)
                    .text_color(colors.foreground)
                    .hover(|style| style.bg(colors.destructive.opacity(0.12)))
            })
            .when(muted && !live && upcoming.is_none(), |view| {
                view.opacity(0.65)
            })
            .when_some(session.clone(), |view, session| {
                view.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        this.focus.focus(window, cx);
                        let ids = this.selected_ids();
                        let bulk = !ids.is_empty();
                        this.menu = Some(NoteMenu {
                            position: event.position,
                            ids: if bulk {
                                ids
                            } else {
                                vec![session.clone()].into()
                            },
                            bulk,
                            event: None,
                            lock: super::note_lock::menu_row(&session, cx)
                                .filter(|_| !bulk)
                                .map(|(_, label, _)| label),
                        });
                        this.menu_index = 0;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
            })
            // The timeline items drag into chat (as context) and into notes (as a mention).
            .when_some(session.clone(), |view, session| {
                view.on_drag(
                    crate::editor::drop::SessionDrag::localized(session, &title, cx),
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                )
            })
            .when_some(event_ids, |view, event_ids| {
                view.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.menu = Some(NoteMenu {
                            position: event.position,
                            ids: Arc::from([]),
                            bulk: false,
                            event: Some(event_ids.clone()),
                            lock: None,
                        });
                        this.menu_index = 0;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
            })
            .on_click(cx.listener({
                let source = entry.source;
                move |this, event: &gpui::ClickEvent, window, cx| {
                    this.focus.focus(window, cx);
                    let id = match source {
                        Source::Session(index) => this.page.items[index].id.clone(),
                        Source::Event(index) => {
                            if event.click_count() == 1 {
                                cx.emit(OpenNote::Event(this.events.events[index].id.clone()));
                            }
                            return;
                        }
                    };
                    let modifiers = event.modifiers();
                    let visible = this.visible_sessions();
                    this.selection.click(
                        id.clone(),
                        &visible,
                        modifiers.secondary(cx),
                        modifiers.shift,
                    );
                    if !modifiers.secondary(cx) && !modifiers.shift {
                        if event.click_count() == 2 {
                            cx.emit(OpenNote::Window(id));
                        } else if event.click_count() == 1 {
                            match super::note_lock::reveal_first(&id, cx) {
                                Some(revealed) => cx
                                    .spawn(async move |this, cx| {
                                        if revealed.await {
                                            let _ = this
                                                .update(cx, |_, cx| cx.emit(OpenNote::Current(id)));
                                        }
                                    })
                                    .detach(),
                                None => cx.emit(OpenNote::Current(id)),
                            }
                        }
                    }
                    cx.notify();
                }
            }))
            .child(match lead {
                Some(name) => super::contacts::facehash(&name, 32., &colors).into_any_element(),
                None => div()
                    .size(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius::LG)
                    .bg(colors.muted)
                    .child(
                        svg()
                            .path("NoteEditIcon.svg")
                            .size(px(15.))
                            .text_color(secondary),
                    )
                    .into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(!folder.is_empty(), |view| {
                        view.child(
                            div()
                                .flex()
                                .items_center()
                                .min_w_0()
                                .flex_shrink_0()
                                .h(px(16.))
                                .gap(px(4.))
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .text_color(secondary)
                                .child(
                                    svg()
                                        .path("workspace/Folder01Icon.svg")
                                        .size(px(12.))
                                        .flex_shrink_0()
                                        .text_color(secondary),
                                )
                                .child(div().min_w_0().truncate().child(folder)),
                        )
                    })
                    .child(div().text_sm().line_height(px(20.)).truncate().child(
                        if title.is_empty() {
                            crate::i18n::t_shared("Untitled", cx)
                        } else {
                            gpui::SharedString::from(title)
                        },
                    ))
                    .when_some(who, |view, who| {
                        view.child(
                            div()
                                .text_xs()
                                .line_height(px(16.))
                                .text_color(secondary)
                                .truncate()
                                .child(gpui::SharedString::from(who)),
                        )
                    })
                    .when(!tags.is_empty(), |view| {
                        view.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex_shrink_0()
                                .h(px(16.))
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .text_color(secondary)
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(gpui::SharedString::from(tags)),
                        )
                    }),
            )
            .when(!time.is_empty(), |view| {
                view.child(
                    super::home::time_text(&time, secondary)
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(secondary),
                )
            });
        div()
            .w_full()
            .relative()
            .group("sidebar-live-item")
            .child(content)
            .when_some(lock_glyph, |view, glyph| {
                view.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(lock_right))
                        .flex()
                        .items_center()
                        .child(glyph),
                )
            })
            .when(spinner, |view| {
                view.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_3()
                        .flex()
                        .items_center()
                        .child(spinner_icon(
                            "sidebar-finalizing",
                            14.,
                            colors.muted_foreground,
                        )),
                )
            })
            .when(live, |view| {
                let on_live = colors.destructive;
                let stop_listening = crate::i18n::t_resolved("Stop listening", cx);
                view.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_3()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id("sidebar-live-stop")
                                .a11y_button(stop_listening.text)
                                .a11y_language(stop_listening.locale)
                                .size_5()
                                .rounded(radius::CONTROL)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(on_live.opacity(0.8))
                                .hover(|style| style.bg(on_live.opacity(0.15)).text_color(on_live))
                                .cursor_pointer()
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(OpenNote::StopListening);
                                }))
                                .child(
                                    div()
                                        .group_hover("sidebar-live-item", |style| style.invisible())
                                        .child(dancing_sticks(
                                            "sidebar-live",
                                            amplitude,
                                            on_live.opacity(0.8),
                                            (13., 14.),
                                            (2., 2.),
                                        )),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .invisible()
                                        .group_hover("sidebar-live-item", |style| style.visible())
                                        .child(
                                            svg()
                                                .path("meeting/SquareIcon.svg")
                                                .size(px(10.))
                                                .text_color(on_live),
                                        ),
                                ),
                        ),
                )
            })
            .when_some(upcoming.filter(|_| !live), |view, upcoming| {
                view.child(
                    div()
                        .absolute()
                        .top_2()
                        .bottom_2()
                        .left(px(6.))
                        .w(px(2.))
                        .rounded(radius::CONTROL)
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .w_full()
                                .h(gpui::relative(upcoming.progress))
                                .rounded(radius::CONTROL)
                                .bg(colors.destructive),
                        ),
                )
            })
            .into_any_element()
    }

    /// The chips at the top of the list (back to the upcoming meeting or to now) and the "Now"
    /// chip below it.
    fn chips(
        &self,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> (Option<gpui::Div>, Option<gpui::Div>) {
        if self.view.grouping != Grouping::Date {
            return (None, None);
        }
        let upcoming = self.timeline.upcoming.as_ref().and_then(|upcoming| {
            let row = self.timeline.item_row(upcoming.item)?;
            (self.visibility(row) != Visibility::Visible)
                .then(|| (row, upcoming.label.clone(), upcoming.locale))
        });
        let now = self
            .timeline
            .now_row()
            .map(|row| (row, self.visibility(row)))
            .filter(|_| upcoming.is_none());
        let bottom = now
            .filter(|(_, visibility)| *visibility == Visibility::Below)
            .map(|(row, _)| {
                div()
                    .absolute()
                    .bottom_2()
                    .left_0()
                    .right_2()
                    .flex()
                    .justify_end()
                    .child(self.now_chip(row, false, colors, cx))
            });
        let now = now.filter(|(_, visibility)| *visibility == Visibility::Above);
        if upcoming.is_none() && now.is_none() {
            return (None, bottom);
        }
        let top = Some(
            div()
                .absolute()
                .top_1()
                .left_0()
                .right_2()
                .flex()
                .flex_col()
                // Right-aligned, so the chips clear the left-aligned date heading under them.
                .items_end()
                .gap_2()
                .when_some(upcoming, |view, (row, label, locale)| {
                    view.child(
                        chip("upcoming-meeting", colors)
                            .w(px(112.))
                            .justify_center()
                            .border_color(colors.destructive)
                            .bg(colors.destructive)
                            .text_color(colors.destructive_foreground)
                            .font_weight(crate::ui::theme::MEDIUM)
                            .child(
                                chip_icon("workspace/ArrowUp02IconBold.svg", 12.)
                                    .text_color(colors.destructive_foreground),
                            )
                            .a11y_button(label.clone())
                            .a11y_language(locale)
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.scroll_row_to(row, 0.45);
                                cx.notify();
                            })),
                    )
                })
                .when_some(now, |view, (row, _)| {
                    view.child(self.now_chip(row, true, colors, cx))
                }),
        );
        (top, bottom)
    }

    fn now_chip(
        &self,
        row: usize,
        up: bool,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let arrow = |path| chip_icon(path, 12.).text_color(colors.foreground);
        let now = crate::i18n::t("Now", cx);
        let go_back = crate::i18n::t_resolved("Go back to now", cx);
        chip(if up { "now-up" } else { "now-down" }, colors)
            .text_color(colors.foreground)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .hover(|style| style.bg(colors.accent))
            .when(up, |view| view.child(arrow("workspace/ArrowUp02Icon.svg")))
            .child(chip_icon("workspace/Sun01Icon.svg", 13.).text_color(colors.warning))
            .child(now)
            .when(!up, |view| {
                view.child(arrow("workspace/ArrowDown02Icon.svg"))
            })
            .a11y_button(go_back.text)
            .a11y_language(go_back.locale)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.scroll_row_to(row, 0.5);
                cx.notify();
            }))
    }

    /// The sticky bucket heading and how far down it covers. Once the bucket's last row hides
    /// behind it, it gives way to a plain mask down to the next heading: a label over no rows
    /// read as an empty group, and without the mask that row would peek out sliced.
    fn sticky_heading(&self, colors: Theme) -> Option<(gpui::Div, Pixels)> {
        let top = self.scroll.logical_scroll_top();
        if top.item_ix == 0 && top.offset_in_item <= px(0.) {
            return None;
        }
        let (index, label, end) = self.timeline.sticky(top.item_ix)?;
        if index == top.item_ix && top.offset_in_item <= px(0.) {
            return None;
        }
        let layer = || {
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                // The page surface, so the pinned heading masks rows without a tinted block.
                .bg(colors.card)
        };
        // The heading, its `pb_1` and the hairline.
        let pinned = px(HEADING_HEIGHT + 5.);
        let viewport = self.scroll.viewport_bounds();
        let next = end
            .and_then(|end| self.scroll.bounds_for_item(end))
            .map(|bounds| bounds.top() - viewport.top())
            .filter(|next| *next < pinned);
        if let Some(next) = next {
            let height = next.max(px(0.));
            return Some((layer().h(height), height));
        }
        Some((
            layer()
                .pb_1()
                .border_b_1()
                .border_color(colors.border)
                .child(heading(label.clone(), colors)),
            pinned,
        ))
    }
}

fn heading(label: Arc<str>, colors: Theme) -> gpui::Div {
    div()
        .h(px(HEADING_HEIGHT))
        .pr_1()
        .pb_1()
        .pl_3()
        .flex()
        .items_end()
        // A quiet label, so the notes are what the eye lands on.
        .text_color(colors.muted_foreground)
        .font_weight(crate::ui::theme::MEDIUM)
        .text_size(px(12.))
        .line_height(px(16.))
        .child(gpui::SharedString::from(label))
}

fn chip(id: &'static str, colors: Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group(id)
        .h_6()
        .flex()
        .items_center()
        .gap_1()
        .px(px(10.))
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(colors.border)
        .bg(colors.card)
        .text_xs()
        .line_height(px(16.))
        .cursor_pointer()
}

fn chip_icon(path: &'static str, size: f32) -> gpui::Svg {
    svg().path(path).size(px(size)).flex_shrink_0()
}

#[derive(Clone, Copy)]
enum NowOffset {
    Above(f32),
    Ratio(f32),
}

struct NowIndicatorLayer {
    scroll: ListState,
    row: usize,
    offset: NowOffset,
    element: Option<gpui::AnyElement>,
}

impl gpui::Element for NowIndicatorLayer {
    type RequestLayoutState = ();
    type PrepaintState = Option<gpui::Bounds<Pixels>>;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style {
            position: gpui::Position::Absolute,
            ..Default::default()
        };
        style.inset.top = px(0.).into();
        style.inset.right = px(0.).into();
        style.inset.bottom = px(0.).into();
        style.inset.left = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Self::PrepaintState {
        let item_bounds = self.scroll.bounds_for_item(self.row)?;
        let y = match self.offset {
            NowOffset::Above(above) => item_bounds.top() + px(above),
            NowOffset::Ratio(ratio) => item_bounds.top() + item_bounds.size.height * ratio,
        };
        let half = px(10.);
        if y + half < bounds.top() || y - half > bounds.bottom() {
            return None;
        }
        let mut element = self.element.take()?;
        let indicator_bounds = gpui::Bounds::new(
            gpui::point(bounds.left(), y - half),
            gpui::size(bounds.size.width, px(20.)),
        );
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            element.layout_as_root(
                gpui::size(bounds.size.width.into(), px(20.).into()),
                window,
                cx,
            );
            element.prepaint_at(indicator_bounds.origin, window, cx);
        });
        self.element = Some(element);
        Some(indicator_bounds)
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if prepaint.is_none() {
            return;
        }
        if let Some(element) = &mut self.element {
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                element.paint(window, cx);
            });
        }
    }
}

impl Render for LibraryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.centre_row(window);
        let colors = theme(window);
        let (offset, remaining) = self.scroll_offset();
        let (chips, bottom_now) = self.chips(colors, cx);
        let sticky = self.sticky_heading(colors);
        let covered = sticky.as_ref().map_or(px(0.), |(_, height)| *height);
        let now_indicator = self.now_indicator(colors, cx);
        div()
            .id("timeline")
            .a11y_group(gpui::Role::List, "Timeline")
            .size_full()
            .relative()
            .track_focus(&self.focus)
            // Home clears the selection on a click elsewhere; a click in the list is not one,
            // so Command-click can add a second note.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if let Some(menu) = &this.menu {
                    let count = menu.labels(cx).len();
                    match event.keystroke.key.as_str() {
                        "escape" => this.menu = None,
                        "down" => this.menu_index = (this.menu_index + 1) % count,
                        "up" => this.menu_index = (this.menu_index + count - 1) % count,
                        "enter" => this.menu_action(this.menu_index, cx),
                        _ => return,
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "delete" || event.keystroke.key == "backspace" {
                    let ids = this.selected_ids();
                    if !ids.is_empty() {
                        cx.emit(OpenNote::DeleteSelected(ids));
                    }
                    cx.stop_propagation();
                    return;
                }
                if matches!(event.keystroke.key.as_str(), "up" | "down") {
                    let visible = this.visible_sessions();
                    if visible.is_empty() {
                        return;
                    }
                    let anchor = this
                        .selection
                        .cursor
                        .as_ref()
                        .and_then(|id| visible.iter().position(|item| item == id));
                    let index = match (event.keystroke.key.as_str(), anchor) {
                        ("up", Some(index)) => index.saturating_sub(1),
                        (_, Some(index)) => (index + 1).min(visible.len() - 1),
                        _ => 0,
                    };
                    this.selection.click(
                        visible[index].clone(),
                        &visible,
                        false,
                        event.keystroke.modifiers.shift,
                    );
                    // Opening a note leaves Home, so the arrows only move; Enter opens.
                    if let Some(row) = this
                        .keys
                        .iter()
                        .position(|key| matches!(key, RowKey::Session(id) if *id == visible[index]))
                    {
                        this.reveal_row(row);
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if event.keystroke.key == "enter" {
                    if let Some(id) = this.selection.current().cloned() {
                        cx.emit(OpenNote::Current(id));
                    }
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.modifiers.secondary(cx) && event.keystroke.key == "a" {
                    this.selection.ids = this.visible_sessions().into_iter().collect();
                    cx.stop_propagation();
                    cx.notify();
                } else if event.keystroke.key == "escape" && !this.selection.ids.is_empty() {
                    this.clear_selection(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                list(
                    self.scroll.clone(),
                    cx.processor(move |this, row: usize, window, cx| {
                        this.render_row(row, window, cx)
                    }),
                )
                .size_full(),
            )
            .when_some(now_indicator, |view, layer| view.child(layer))
            // Rows fade out at both clipped edges rather than being cut by a hard line.
            .when(offset > px(0.), |view| {
                view.child(crate::ui::scroll::edge_fade(true, colors.card).top(covered))
            })
            .when(remaining > px(0.5), |view| {
                view.child(crate::ui::scroll::edge_fade(false, colors.card))
            })
            .when_some(sticky, |view, (sticky, _)| view.child(sticky))
            .when_some(chips, |view, chips| view.child(chips))
            .when_some(bottom_now, |view, chip| view.child(chip))
            .when_some(self.menu.clone(), |view, menu| {
                let labels = menu.labels(cx);
                let menu_count = labels.len();
                view.child(gpui::deferred(
                    gpui::anchored()
                        .position(menu.position)
                        .snap_to_window_with_margin(px(8.))
                        .child(
                            div()
                                .id("note-context-menu")
                                .role(gpui::Role::Menu)
                                .w(px(224.))
                                .p_1()
                                .rounded(radius::LG)
                                .bg(colors.card)
                                .border_1()
                                .border_color(colors.border)
                                .occlude()
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                    this.menu = None;
                                    cx.notify();
                                }))
                                .children(labels.into_iter().enumerate().map(|(index, label)| {
                                    // Every event action deletes; a note menu ends with its delete.
                                    let destructive =
                                        menu.event.is_some() || index + 1 == menu_count;
                                    let highlight = if destructive {
                                        colors.alert
                                    } else {
                                        colors.accent
                                    };
                                    div()
                                        .id(index)
                                        .h(px(30.))
                                        .px_3()
                                        .rounded(radius::CONTROL)
                                        .flex()
                                        .items_center()
                                        .text_sm()
                                        .cursor_pointer()
                                        .when(destructive, |view| {
                                            view.text_color(colors.destructive)
                                        })
                                        .when(index == self.menu_index, |view| view.bg(highlight))
                                        .hover(|style| style.bg(highlight))
                                        .a11y_menu_item(label.clone())
                                        .child(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.menu_action(index, cx);
                                        }))
                                })),
                        ),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_headings_have_no_fill_of_their_own() {
        // Light Paper's background is cream but the list sits on the card surface, so a
        // filled heading showed as a short tinted block behind "Today".
        for colors in [Theme::light(), Theme::dark()] {
            let mut label = heading("Today".into(), colors);
            assert!(gpui::Styled::style(&mut label).background.is_none());
        }
    }

    #[gpui::test]
    fn opening_a_note_scrolls_only_a_hidden_timeline_row_into_view(cx: &mut gpui::TestAppContext) {
        let items: Vec<desktop_runtime::SessionSummary> = (0..60)
            .map(|day| {
                let at: Arc<str> = (Utc::now() - chrono::Duration::days(day + 1))
                    .to_rfc3339()
                    .into();
                desktop_runtime::SessionSummary {
                    id: SessionId(format!("note-{day}").into()),
                    title: format!("Note {day}").into(),
                    updated_at: at.clone(),
                    created_at: at,
                    folder_path: "".into(),
                    tag_line: "".into(),
                    event_start: "".into(),
                    event_end: "".into(),
                    has_event: false,
                    has_content: false,
                    participants: "".into(),
                }
            })
            .collect();
        cx.update(crate::ui::theme::UiFonts::init);
        let (library, cx) = cx.add_window_view(|_, cx| LibraryView::new(cx));
        cx.simulate_resize(gpui::size(px(280.), px(400.)));
        let page = |count: usize| {
            Arc::new(LibraryPage {
                items: items[..count].to_vec().into(),
                offset: 0,
                has_more: false,
            })
        };
        library.update(cx, |library, cx| library.set_page(page(59), cx));
        cx.run_until_parked();
        let offset = |cx: &mut gpui::VisualTestContext| {
            library.read_with(cx, |library, _| library.scroll.logical_scroll_top())
        };
        let top = offset(cx);
        library.update(cx, |library, cx| {
            library.set_active(Some(SessionId("note-2".into())), cx)
        });
        cx.run_until_parked();
        assert_eq!(offset(cx), top, "a visible row stays put");
        let assert_shown = |id: &str, cx: &mut gpui::VisualTestContext| {
            library.read_with(cx, |library, _| {
                let row = library
                    .keys
                    .iter()
                    .position(|key| matches!(key, RowKey::Session(row) if row.0.as_ref() == id))
                    .unwrap();
                let viewport = library.scroll.viewport_bounds();
                let bounds = library.scroll.bounds_for_item(row).unwrap();
                assert!(
                    bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
                    "{id} is in view"
                );
            });
        };
        // The last rows cannot scroll to the top, so they are centred from where they land.
        library.update(cx, |library, cx| {
            library.set_active(Some(SessionId("note-58".into())), cx)
        });
        cx.run_until_parked();
        assert!(
            offset(cx).item_ix > top.item_ix,
            "a hidden row scrolls into view"
        );
        assert_shown("note-58", cx);
        // A note opened before its row loads, like one created from a calendar event, is
        // revealed once the row arrives.
        library.update(cx, |library, cx| {
            library.set_active(Some(SessionId("note-2".into())), cx);
            library.set_active(Some(SessionId("note-59".into())), cx);
        });
        cx.run_until_parked();
        library.update(cx, |library, cx| library.set_page(page(60), cx));
        cx.run_until_parked();
        assert_shown("note-59", cx);
    }

    #[gpui::test]
    fn command_click_adds_a_second_note_inside_a_surface_that_clears_on_mouse_down(
        cx: &mut gpui::TestAppContext,
    ) {
        // Home clears the selection on any left mouse down around the list.
        struct Home {
            library: gpui::Entity<LibraryView>,
        }
        impl Render for Home {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let library = self.library.clone();
                div()
                    .size_full()
                    .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                        library.update(cx, |library, cx| library.clear_selection(cx))
                    })
                    .child(self.library.clone())
            }
        }
        let items: Vec<desktop_runtime::SessionSummary> = (0..2)
            .map(|day| {
                let at: Arc<str> = (Utc::now() - chrono::Duration::days(day + 1))
                    .to_rfc3339()
                    .into();
                desktop_runtime::SessionSummary {
                    id: SessionId(format!("note-{day}").into()),
                    title: format!("Note {day}").into(),
                    updated_at: at.clone(),
                    created_at: at,
                    folder_path: "".into(),
                    tag_line: "".into(),
                    event_start: "".into(),
                    event_end: "".into(),
                    has_event: false,
                    has_content: true,
                    participants: "".into(),
                }
            })
            .collect();
        cx.update(crate::ui::theme::UiFonts::init);
        let (home, cx) = cx.add_window_view(|_, cx| Home {
            library: cx.new(LibraryView::new),
        });
        cx.simulate_resize(gpui::size(px(400.), px(400.)));
        let library = home.read_with(cx, |home, _| home.library.clone());
        library.update(cx, |library, cx| {
            library.set_page(
                Arc::new(LibraryPage {
                    items: items.into(),
                    offset: 0,
                    has_more: false,
                }),
                cx,
            )
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let centres: Vec<_> = library.read_with(cx, |library, _| {
            library
                .keys
                .iter()
                .enumerate()
                .filter(|(_, key)| matches!(key, RowKey::Session(_)))
                .map(|(row, _)| library.scroll.bounds_for_item(row).unwrap().center())
                .collect()
        });
        assert_eq!(centres.len(), 2);
        let command = cx.update(|_, cx| gpui::Modifiers::secondary_key(cx));
        for centre in centres {
            cx.simulate_click(centre, command);
            cx.run_until_parked();
        }
        assert_eq!(
            library.read_with(cx, |library, _| library.selected_ids().len()),
            2
        );
    }

    #[gpui::test]
    fn one_wheel_event_scrolls_its_whole_distance_past_rows_not_drawn_yet(
        cx: &mut gpui::TestAppContext,
    ) {
        let items: Vec<desktop_runtime::SessionSummary> = (0..700)
            .map(|day| {
                let at: Arc<str> = (Utc::now() - chrono::Duration::days(day + 1))
                    .to_rfc3339()
                    .into();
                desktop_runtime::SessionSummary {
                    id: SessionId(format!("note-{day}").into()),
                    title: format!("Note {day}").into(),
                    updated_at: at.clone(),
                    created_at: at,
                    folder_path: "".into(),
                    tag_line: "".into(),
                    event_start: "".into(),
                    event_end: "".into(),
                    has_event: false,
                    has_content: false,
                    participants: "".into(),
                }
            })
            .collect();
        cx.update(crate::ui::theme::UiFonts::init);
        let (library, cx) = cx.add_window_view(|_, cx| LibraryView::new(cx));
        cx.simulate_resize(gpui::size(px(280.), px(400.)));
        let set_page = |count: usize, cx: &mut gpui::VisualTestContext| {
            library.update(cx, |library, cx| {
                library.set_page(
                    Arc::new(LibraryPage {
                        items: items[..count].to_vec().into(),
                        offset: 0,
                        has_more: false,
                    }),
                    cx,
                )
            });
            cx.run_until_parked();
        };
        // Startup shows an empty page before the library query returns.
        set_page(0, cx);
        set_page(500, cx);
        // One Windows wheel event for 32 notches at three lines each.
        cx.simulate_event(gpui::ScrollEvent {
            position: gpui::point(px(140.), px(200.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -96.)),
            ..Default::default()
        });
        cx.run_until_parked();
        let top = |cx: &mut gpui::VisualTestContext| {
            library.read_with(cx, |library, _| library.scroll.logical_scroll_top())
        };
        let scrolled = top(cx);
        // 1,920 px passes roughly 23 rows of 54 px notes and 28 px headings.
        assert!(
            scrolled.item_ix >= 18,
            "the list stopped at row {}",
            scrolled.item_ix
        );
        // Older notes arriving in bulk below the viewport leave the visible rows in place.
        set_page(700, cx);
        assert_eq!(top(cx), scrolled);
    }

    #[test]
    fn opening_a_note_sets_the_range_anchor_without_selecting_it_for_deletion() {
        let ids = ["a", "b", "c"].map(|id| SessionId(id.into()));
        let mut selection = Selection::default();
        selection.click(ids[0].clone(), &ids, false, false);
        assert!(selection.ids.is_empty());
        selection.click(ids[2].clone(), &ids, false, true);
        assert_eq!(selection.ids, HashSet::from(ids.clone()));
        selection.click(ids[1].clone(), &ids, false, false);
        assert!(selection.ids.is_empty());
        assert_eq!(selection.anchor, Some(ids[1].clone()));
    }

    #[test]
    fn enter_opens_the_row_a_shift_arrow_moved_to() {
        let ids = ["a", "b", "c"].map(|id| SessionId(id.into()));
        let mut selection = Selection::default();
        selection.click(ids[0].clone(), &ids, false, false);
        selection.click(ids[2].clone(), &ids, false, true);
        assert_eq!(selection.current(), Some(&ids[2]));
    }

    #[test]
    fn range_selection_uses_stable_visible_ids_and_survives_cancelled_actions() {
        let ids = ["a", "b", "c", "d"].map(|id| SessionId(id.into()));
        let mut selection = Selection::default();
        selection.click(ids[1].clone(), &ids, false, false);
        selection.click(ids[3].clone(), &ids, false, true);
        assert_eq!(selection.ids.len(), 3);
        selection.click(ids[2].clone(), &ids, true, false);
        assert_eq!(selection.ids.len(), 2);
        assert!(selection.ids.contains(&ids[1]));
        selection.click(ids[0].clone(), &ids[..1], false, true);
        assert_eq!(selection.ids, HashSet::from([ids[0].clone()]));
    }

    #[gpui::test]
    fn now_indicator_overlay_extends_unclipped_across_following_heading(
        cx: &mut gpui::TestAppContext,
    ) {
        use chrono::Timelike;

        let now = Utc::now();
        let tz = if (2..22).contains(&now.hour()) {
            chrono_tz::UTC
        } else {
            chrono_tz::Pacific::Honolulu
        };
        let note = |id: &str, at: chrono::DateTime<Utc>| {
            let at: Arc<str> = at.to_rfc3339().into();
            desktop_runtime::SessionSummary {
                id: SessionId(id.into()),
                title: id.into(),
                updated_at: at.clone(),
                created_at: at,
                folder_path: "".into(),
                tag_line: "".into(),
                event_start: "".into(),
                event_end: "".into(),
                has_event: false,
                has_content: true,
                participants: "".into(),
            }
        };
        // Notes on both sides of now, so the line sits between them.
        let page = Arc::new(LibraryPage {
            items: Arc::from([
                note("Later note", now + chrono::Duration::minutes(30)),
                note("Yesterday note", now - chrono::Duration::days(1)),
            ]),
            offset: 0,
            has_more: false,
        });
        cx.update(crate::ui::theme::UiFonts::init);
        let (library, cx) = cx.add_window_view(|_, cx| LibraryView::new(cx));
        cx.simulate_resize(gpui::size(px(280.), px(400.)));
        library.update(cx, |library, cx| {
            library.set_clock(false, Some(tz), cx);
            library.set_page(page, cx);
        });
        let mut indicator = None;
        for _ in 0..40 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            if let Some(bounds) = cx.debug_bounds("timeline-current-time") {
                indicator = Some(bounds);
                break;
            }
        }
        let indicator = indicator.expect("now indicator bounds rendered");
        let (row_bounds, next_bounds) = library.read_with(cx, |library, _| {
            let now_row = library.timeline.now_row().expect("now row");
            (
                library.scroll.bounds_for_item(now_row).unwrap(),
                library.scroll.bounds_for_item(now_row + 1).unwrap(),
            )
        });
        assert_eq!(indicator.size.height, px(20.));
        assert_eq!(indicator.top(), row_bounds.top() - px(10.));
        assert!(indicator.bottom() > next_bounds.top());
        assert!(cx.debug_bounds("timeline-current-time-badge").is_none());

        let overlap = gpui::point(
            indicator.center().x,
            (next_bounds.top() + indicator.bottom()) * 0.5,
        );
        cx.simulate_mouse_move(overlap, None, gpui::Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        let badge = cx
            .debug_bounds("timeline-current-time-badge")
            .expect("hovered now badge bounds rendered");
        assert!(badge.contains(&overlap));
        assert!(badge.bottom() > next_bounds.top());

        cx.simulate_mouse_move(gpui::point(px(1.), px(1.)), None, gpui::Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("timeline-current-time-badge").is_none());
    }

    #[test]
    fn timeline_headings_tag_resolved_language_without_tagging_user_folders() {
        use chrono::Timelike;
        use gpui::{Entity, Role};

        struct Host {
            library: Entity<LibraryView>,
        }

        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                crate::i18n::locale_scope(
                    "app-locale-root",
                    crate::i18n::SOURCE_LOCALE,
                    div().size_full().child(self.library.clone()),
                )
            }
        }

        let now = Utc::now();
        let tz = if (2..22).contains(&now.hour()) {
            chrono_tz::UTC
        } else {
            chrono_tz::Pacific::Honolulu
        };
        let session = |id: &str, title: &str, at: chrono::DateTime<Utc>, folder: &str| {
            let at: Arc<str> = at.to_rfc3339().into();
            desktop_runtime::SessionSummary {
                id: SessionId(id.into()),
                title: title.into(),
                updated_at: at.clone(),
                created_at: at,
                folder_path: folder.into(),
                tag_line: "".into(),
                event_start: "".into(),
                event_end: "".into(),
                has_event: false,
                has_content: false,
                participants: "".into(),
            }
        };
        // A note prepared for tomorrow's meeting; meetings without a note list in Coming up.
        let page = Arc::new(LibraryPage {
            items: Arc::from([
                session("tomorrow", "Standup", now + chrono::Duration::days(1), ""),
                session("today", "Morning notes", now, "Clients"),
                session(
                    "last-week",
                    "Last week",
                    now - chrono::Duration::days(7),
                    "",
                ),
            ]),
            offset: 0,
            has_more: false,
        });
        let window = crate::ui::a11y::TestA11yWindow::open(
            gpui::size(px(280.), px(480.)),
            |cx| cx.set_global(crate::i18n::LocaleState::new("es")),
            move |_, cx| {
                let library = cx.new(LibraryView::new);
                library.update(cx, |library, cx| {
                    library.set_clock(false, Some(tz), cx);
                    library.set_page(page, cx);
                });
                Host { library }
            },
        );

        let tree = window.draw_tree();
        assert_eq!(
            tree.find(Role::Heading, "Today").effective_language(),
            Some("en")
        );
        assert_eq!(
            tree.find(Role::Heading, "Tomorrow").effective_language(),
            Some("en")
        );
        assert_eq!(
            tree.find(Role::Heading, "Previous 7 days")
                .effective_language(),
            Some("en")
        );

        window.set_locale("ko");
        let ko_tree = window.draw_tree();
        assert_eq!(
            ko_tree.find(Role::Heading, "Today").effective_language(),
            Some("en")
        );
        assert_eq!(
            ko_tree.find(Role::Heading, "Tomorrow").effective_language(),
            Some("en")
        );

        window.update_view(|host, _, cx| {
            host.library.update(cx, |library, cx| {
                library.set_view(
                    View {
                        grouping: Grouping::Folder,
                        ordering: super::timeline::Ordering::Newest,
                    },
                    cx,
                );
            });
        });
        let folder_tree = window.draw_tree();
        assert_eq!(
            folder_tree.find(Role::Heading, "Clients").raw().language(),
            None
        );
        let no_folder = crate::i18n::t_resolved_for("ko", "No folder");
        assert_eq!(
            folder_tree
                .find(Role::Heading, no_folder.text)
                .effective_language(),
            Some(no_folder.locale)
        );
    }

    #[gpui::test]
    fn select_all_and_bulk_delete_skip_hidden_empty_past_notes(cx: &mut gpui::TestAppContext) {
        cx.update(crate::ui::theme::UiFonts::init);
        cx.update(|cx| cx.set_global(crate::i18n::LocaleState::default()));
        let newer: Arc<str> = (Utc::now() - chrono::Duration::days(1)).to_rfc3339().into();
        let past_start: Arc<str> = (Utc::now() - chrono::Duration::days(2)).to_rfc3339().into();
        let past_end: Arc<str> = (Utc::now() - chrono::Duration::days(2)
            + chrono::Duration::minutes(30))
        .to_rfc3339()
        .into();
        let page = Arc::new(LibraryPage {
            items: Arc::from([
                desktop_runtime::SessionSummary {
                    id: SessionId("visible-1".into()),
                    title: "Project notes".into(),
                    created_at: newer.clone(),
                    updated_at: newer,
                    folder_path: "".into(),
                    tag_line: "".into(),
                    event_start: "".into(),
                    event_end: "".into(),
                    has_event: false,
                    has_content: true,
                    participants: "".into(),
                },
                desktop_runtime::SessionSummary {
                    id: SessionId("hidden-empty-event".into()),
                    title: "Skipped standup".into(),
                    created_at: past_start.clone(),
                    updated_at: past_start.clone(),
                    folder_path: "".into(),
                    tag_line: "".into(),
                    event_start: past_start.clone(),
                    event_end: past_end,
                    has_event: true,
                    has_content: false,
                    participants: "".into(),
                },
                desktop_runtime::SessionSummary {
                    id: SessionId("visible-2".into()),
                    title: "Design review".into(),
                    created_at: past_start.clone(),
                    updated_at: past_start,
                    folder_path: "".into(),
                    tag_line: "".into(),
                    event_start: "".into(),
                    event_end: "".into(),
                    has_event: false,
                    has_content: true,
                    participants: "".into(),
                },
            ]),
            offset: 0,
            has_more: false,
        });
        let (library, cx) = cx.add_window_view(|_, cx| {
            let mut library = LibraryView::new(cx);
            library.set_page(page, cx);
            library
        });
        let deleted = Arc::new(std::sync::Mutex::new(Vec::<Arc<[SessionId]>>::new()));
        let recorded = deleted.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&library, move |_, event, _| {
                if let OpenNote::DeleteSelected(ids) = event {
                    recorded.lock().unwrap().push(ids.clone());
                }
            })
        });
        cx.update(|window, cx| {
            let focus = library.read(cx).focus.clone();
            focus.focus(window, cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        cx.simulate_keystrokes("backspace");
        let batches = deleted.lock().unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(
            batches[0].as_ref(),
            &[SessionId("visible-1".into()), SessionId("visible-2".into())]
        );
    }
}
