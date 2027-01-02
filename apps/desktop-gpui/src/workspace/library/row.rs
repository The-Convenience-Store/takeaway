//! A timeline row's entry, look and content; `render_item` adds the overlays.

use std::sync::Arc;

use chrono::{Datelike, Utc};
use desktop_runtime::SessionId;
use gpui::{Context, Window, div, prelude::*, px, svg};

use super::{LibraryView, NOTE_ROW_HEIGHT, NoteMenu, OpenNote, folder_label};
use crate::meeting::live::{LiveState, SessionMode};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{Theme, radius};
use crate::workspace::timeline::{Source, Upcoming, local_time, timestamp};
use crate::workspace::{contacts, home, note_lock};

/// The note or calendar event behind a row.
pub(super) struct RowEntry {
    source: Source,
    time: String,
    muted: bool,
    pub(super) upcoming: Option<Upcoming>,
    event_opening: bool,
    event_ids: Option<(Arc<str>, Arc<str>)>,
    id: gpui::SharedString,
    title: Arc<str>,
    folder: String,
    tags: Arc<str>,
    session: Option<SessionId>,
    who: Option<(Arc<str>, bool)>,
}

/// A row's state on screen: live, selected, locked, and the text and colour that follow.
pub(super) struct RowLook {
    lead: Option<String>,
    who: Option<String>,
    pub(super) live: bool,
    pub(super) amplitude: f32,
    selected: bool,
    pub(super) spinner: bool,
    pub(super) lock_glyph: Option<gpui::Svg>,
    pub(super) lock_right: f32,
    extra_rows: usize,
    label: String,
    cursor: bool,
    secondary: gpui::Hsla,
}

impl LibraryView {
    pub(super) fn row_entry(&self, item: usize, date_grouping: bool) -> RowEntry {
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
        RowEntry {
            source: entry.source,
            time,
            muted,
            upcoming,
            event_opening,
            event_ids,
            id,
            title,
            folder,
            tags,
            session,
            who,
        }
    }

    pub(super) fn row_look(&self, entry: &RowEntry, colors: Theme, cx: &gpui::App) -> RowLook {
        let RowEntry {
            time,
            event_opening,
            title,
            folder,
            tags,
            session,
            ..
        } = entry;
        // The first attendee's initials lead the row; a note glyph when nobody is known.
        let lead = entry
            .who
            .as_ref()
            .and_then(|(participants, _)| participants.split('\u{1f}').next())
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned);
        let who = entry.who.as_ref().and_then(|(participants, has_event)| {
            home::attendees(participants, *has_event, crate::i18n::current_locale(cx))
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
        let spinner = *event_opening || !selected && !live && mode == SessionMode::Finalizing;
        // The row puts the lock before the spinner, inside the item's padding.
        let lock_glyph = session
            .as_ref()
            .and_then(|id| note_lock::glyph(id, colors.muted_foreground, cx));
        let lock_right = if live { 40. } else { 12. } + if spinner { 22. } else { 0. };
        let extra_rows = usize::from(!folder.is_empty()) + usize::from(!tags.is_empty());
        // The row is a `<button>` named by its visible text.
        let untitled = crate::i18n::t("Untitled", cx);
        let locked_note = crate::i18n::t("Locked note", cx);
        let label = [
            folder.as_str(),
            if title.is_empty() { untitled } else { title },
            who.as_deref().unwrap_or_default(),
            time,
            tags,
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
        let cursor = session.is_some() && self.selection.cursor == *session;
        // The live note sits on a pale alert tint with ink text; its time and marks are red.
        let secondary = if live {
            colors.alert_foreground
        } else {
            colors.muted_foreground
        };
        RowLook {
            lead,
            who,
            live,
            amplitude,
            selected,
            spinner,
            lock_glyph,
            lock_right,
            extra_rows,
            label,
            cursor,
            secondary,
        }
    }

    pub(super) fn row_content(
        &self,
        entry: &RowEntry,
        look: &RowLook,
        colors: Theme,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (live, selected, cursor, secondary) =
            (look.live, look.selected, look.cursor, look.secondary);
        // The Tab key's fill is on the keyboard's row, over whatever look the row already has.
        let filled = cursor && crate::ui::a11y::keyboard_fill_shows(&self.focus, window);
        let secondary = if live {
            secondary
        } else {
            crate::ui::a11y::words_on_fill(secondary, filled, &colors)
        };
        div()
            .id(entry.id.clone())
            .a11y_row(look.label.clone(), selected)
            .when(cursor, |view| view.aria_active_descendant())
            .w_full()
            .min_w_0()
            .h(px(NOTE_ROW_HEIGHT + 18. * look.extra_rows as f32))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .when(entry.upcoming.is_some(), |view| view.pl_4())
            .when(live, |view| view.pr_10())
            .when(look.lock_glyph.is_some(), |view| {
                view.pr(px(look.lock_right + 22.))
            })
            .cursor_pointer()
            .rounded(radius::LG)
            .overflow_hidden()
            .when(!selected && !live, |view| {
                view.hover(|style| style.bg(colors.accent.opacity(0.5)))
            })
            .when(selected, |view| view.bg(colors.accent))
            // The keyboard's row, highlighted without opening it.
            .when(cursor && !filled && !selected && !live, |view| {
                view.bg(colors.accent.opacity(0.5))
            })
            .when(live, |view| {
                view.bg(colors.alert)
                    .text_color(colors.foreground)
                    .hover(|style| style.bg(colors.destructive.opacity(0.12)))
            })
            .when(
                entry.muted && !filled && !live && entry.upcoming.is_none(),
                |view| view.opacity(0.65),
            )
            .when_some(entry.session.clone(), |view, session| {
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
                            lock: note_lock::menu_row(&session, cx)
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
            .when_some(entry.session.clone(), |view, session| {
                view.on_drag(
                    crate::editor::drop::SessionDrag::localized(session, &entry.title, cx),
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                )
            })
            .when_some(entry.event_ids.clone(), |view, event_ids| {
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
                            match note_lock::reveal_first(&id, cx) {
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
            .when(filled, |view| {
                view.keyboard_filled(entry.id.clone(), &self.focus, false, window)
            })
            .child(match &look.lead {
                Some(name) => contacts::facehash(name, 32., &colors).into_any_element(),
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
            .child(row_text(entry, look, secondary, cx))
            .when(!entry.time.is_empty(), |view| {
                view.child(
                    home::time_text(&entry.time, secondary)
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(secondary),
                )
            })
    }
}

/// The row's middle column: folder, title, attendees and tags.
fn row_text(entry: &RowEntry, look: &RowLook, secondary: gpui::Hsla, cx: &gpui::App) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(!entry.folder.is_empty(), |view| {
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
                    .child(div().min_w_0().truncate().child(entry.folder.clone())),
            )
        })
        .child(
            div()
                .text_sm()
                .line_height(px(20.))
                .truncate()
                .child(if entry.title.is_empty() {
                    crate::i18n::t_shared("Untitled", cx)
                } else {
                    gpui::SharedString::from(entry.title.clone())
                }),
        )
        .when_some(look.who.clone(), |view, who| {
            view.child(
                div()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(secondary)
                    .truncate()
                    .child(gpui::SharedString::from(who)),
            )
        })
        .when(!entry.tags.is_empty(), |view| {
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
                    .child(gpui::SharedString::from(entry.tags.clone())),
            )
        })
}
