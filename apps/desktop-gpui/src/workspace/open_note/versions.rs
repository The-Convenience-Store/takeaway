//! The save conflict banner and version history dialog

use std::sync::Arc;

use desktop_runtime::{CancellationToken, RuntimeHandle, ServiceError};
use futures::{
    FutureExt,
    future::{Either, select},
};
use gpui::{
    AnyElement, AnyView, Context, Entity, FocusHandle, MouseButton, ScrollHandle, SharedString,
    Subscription, Window, anchored, deferred, div, point, prelude::*, px,
};
use serde_json::{Value, json};

use super::{NoteView, icon};
use crate::ui::a11y::Accessible;
use crate::{
    chat::state::distance_to_now,
    editor::EditorPane,
    ui::theme::{MEDIUM, Theme, radius},
};

const VERSIONS_SQL: &str = "SELECT id, body, body_format, created_at
  FROM session_document_versions WHERE document_id = ?
  ORDER BY created_at DESC, id DESC LIMIT 50";

const PREVIEW_LENGTH: usize = 160;

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    id: Arc<str>,
    at_ms: i64,
    body: Arc<str>,
    body_format: Arc<str>,
}

/// The open note's save conflict and its version history dialog.
#[derive(Default)]
pub(super) struct Versions {
    /// The memo's save conflict, mirrored so the banner re-renders only when it changes (summary
    /// editors mirror theirs in `SummaryEditor`).
    memo_conflict: bool,
    memo_observer: Option<Subscription>,
    history: Option<History>,
}

struct History {
    rows: Vec<Value>,
    entries: Vec<(Entry, SharedString)>,
    restoring: bool,
    error: Option<String>,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    scroll: ScrollHandle,
    cancel: CancellationToken,
}

impl Drop for Versions {
    fn drop(&mut self) {
        if let Some(history) = &self.history {
            history.cancel.cancel();
        }
    }
}

impl NoteView {
    /// Drops the earlier note's conflict state and history dialog.
    pub(super) fn reset_versions(&mut self) {
        self.versions = Versions::default();
    }

    /// The memo editor's save conflicts show in the same banner.
    pub(super) fn observe_memo(&mut self, content: &AnyView, cx: &mut Context<Self>) {
        let Ok(editor) = content.clone().downcast::<EditorPane>() else {
            return;
        };
        self.versions.memo_conflict = editor.read(cx).save_conflict();
        self.versions.memo_observer = Some(cx.observe(&editor, |this, editor, cx| {
            let conflict = editor.read(cx).save_conflict();
            if conflict != this.versions.memo_conflict {
                this.versions.memo_conflict = conflict;
                cx.notify();
            }
        }));
    }

    pub(super) fn memo(&self) -> Option<Entity<EditorPane>> {
        self.content.clone()?.downcast::<EditorPane>().ok()
    }

    /// The note's editors whose save lost to another revision: the memo, then its summaries.
    pub(super) fn conflicted_editors(&self, cx: &gpui::App) -> Vec<Entity<EditorPane>> {
        self.memo()
            .into_iter()
            .chain(
                self.summary_editors
                    .values()
                    .map(|summary| summary.editor.clone()),
            )
            .filter(|editor| editor.read(cx).save_conflict())
            .collect()
    }

    pub(super) fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.current else {
            return;
        };
        let cancel = CancellationToken::new();
        let focus = cx.focus_handle();
        self.versions.history = Some(History {
            rows: Vec::new(),
            entries: Vec::new(),
            restoring: false,
            error: None,
            focus: focus.clone(),
            return_focus: window.focused(cx),
            scroll: ScrollHandle::new(),
            cancel: cancel.clone(),
        });
        focus.focus(window, cx);
        watch_rows(
            &self.runtime,
            VERSIONS_SQL,
            vec![json!(session.summary.id)],
            cancel,
            cx,
            |this, rows, cx| {
                if let (Some(history), Ok(rows)) = (&mut this.versions.history, rows) {
                    history.rows = rows;
                    this.refresh_history(cx);
                }
            },
        );
        cx.notify();
    }

    /// Rebuilds the dialog's entries when the stored versions change.
    fn refresh_history(&mut self, cx: &mut Context<Self>) {
        if let Some(history) = &mut self.versions.history {
            history.entries = entries(&history.rows)
                .into_iter()
                .map(|entry| {
                    let preview = preview(&entry.body, &entry.body_format);
                    (entry, preview.into())
                })
                .collect();
            cx.notify();
        }
    }

    fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(history) = self.versions.history.take() {
            history.cancel.cancel();
            if let Some(focus) = history.return_focus {
                focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    /// "Keep this version": the shown draft stays.
    pub(super) fn keep_this_version(&mut self, cx: &mut Context<Self>) {
        for editor in self.conflicted_editors(cx) {
            editor.update(cx, |editor, cx| editor.keep_draft(cx));
        }
    }

    /// "Use the other version": the stored value replaces the shown one.
    fn use_other_version(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.conflicted_editors(cx).into_iter().next() {
            editor.update(cx, |editor, cx| editor.use_external(cx));
        }
    }

    fn restore_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(memo), Some(history)) = (self.memo(), &mut self.versions.history) else {
            return;
        };
        let Some((entry, _)) = history.entries.get(index).cloned() else {
            return;
        };
        history.restoring = true;
        history.error = None;
        let restore = memo.update(cx, |memo, cx| {
            memo.restore(entry.body, entry.body_format, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = restore.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => this.close_history(window, cx),
                    Err(error) => {
                        if let Some(history) = &mut this.versions.history {
                            history.restoring = false;
                            history.error = Some(error);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The conflict banner, above the note's content.
    pub(super) fn conflict_banner(
        &self,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.conflicted_editors(cx).is_empty() {
            return None;
        }
        let amber = colors.warning;
        // A save that lost to another revision has nothing to restore; nothing was kept yet,
        // so it says so.
        let text = "This note was changed somewhere else while you were editing. Your edits are not saved yet.";
        let keep_label = crate::i18n::t("Keep this version", cx);
        let use_other_label = crate::i18n::t("Use the other version", cx);
        let history_label = crate::i18n::t("History", cx);
        Some(
            div()
                .flex_shrink_0()
                .px(px(12.))
                .pt_1()
                .pb_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded(radius::LG)
                        .border_1()
                        .border_color(amber.opacity(0.35))
                        .bg(amber.opacity(0.1))
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_start()
                                .gap(px(10.))
                                .child(icon("product/TriangleAlertIcon.svg", 16., amber).mt(px(2.)))
                                .child(
                                    div()
                                        .id("conflict-message")
                                        .a11y_status(text, false)
                                        .min_w_0()
                                        .text_size(px(13.))
                                        .line_height(px(20.))
                                        .font_weight(MEDIUM)
                                        .text_color(colors.foreground)
                                        .child(text),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_end()
                                .gap_2()
                                .child(
                                    button("conflict-keep", keep_label, true, false, colors)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.keep_this_version(cx)
                                            }),
                                        ),
                                )
                                .child(
                                    button(
                                        "conflict-use-other",
                                        use_other_label,
                                        true,
                                        false,
                                        colors,
                                    )
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.use_other_version(cx)),
                                    ),
                                )
                                .child(
                                    button("conflict-history", history_label, false, false, colors)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_history(window, cx)
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The version history dialog, over the whole window.
    pub(super) fn history_dialog(
        &self,
        colors: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let history = self.versions.history.as_ref()?;
        let size = window.viewport_size();
        let now = chrono::Utc::now();
        let no_earlier = crate::i18n::t_resolved("No earlier versions yet.", cx);
        let empty_note = crate::i18n::t_shared("Empty note", cx);
        let restore_label = crate::i18n::t("Restore", cx);
        let version_history = crate::i18n::t_resolved("Version history", cx);
        let version_history_desc =
            crate::i18n::t("Earlier versions of this note, newest first.", cx);
        let close_label = crate::i18n::t_resolved("Close", cx);
        let list =
            if history.entries.is_empty() {
                div()
                    .id("version-history-empty")
                    .a11y_text(no_earlier.text)
                    .a11y_language(no_earlier.locale)
                    .py_6()
                    .text_center()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(colors.muted_foreground)
                    .child(no_earlier.text)
                    .into_any_element()
            } else {
                div()
                    .id("version-history-list")
                    .a11y_group(gpui::Role::List, "Versions")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&history.scroll)
                    .children(history.entries.iter().enumerate().map(
                        |(index, (entry, preview))| {
                            let at = chrono::DateTime::from_timestamp_millis(entry.at_ms)
                                .filter(|_| entry.at_ms > 0)
                                .map(|at| distance_to_now(at, now));
                            let preview = if preview.is_empty() {
                                empty_note.clone()
                            } else {
                                preview.clone()
                            };
                            div()
                                .id(("version", index))
                                .role(gpui::Role::ListItem)
                                .aria_label(
                                    [at.as_deref(), Some(&preview)]
                                        .into_iter()
                                        .flatten()
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                )
                                .flex()
                                .flex_shrink_0()
                                .items_start()
                                .justify_between()
                                .gap_3()
                                .py_3()
                                .when(index > 0, |row| {
                                    row.border_t_1().border_color(colors.border.opacity(0.6))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .line_height(px(16.5))
                                                .text_color(colors.muted_foreground)
                                                .children(at),
                                        )
                                        .child(
                                            div()
                                                .mt_1()
                                                .text_xs()
                                                .line_height(px(20.))
                                                .text_color(colors.muted_foreground)
                                                .line_clamp(3)
                                                .child(preview),
                                        ),
                                )
                                .child(
                                    button(
                                        ("version-restore", index),
                                        restore_label,
                                        true,
                                        history.restoring,
                                        colors,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.restore_entry(index, window, cx)
                                        },
                                    )),
                                )
                        },
                    ))
                    .into_any_element()
            };
        let dialog = crate::i18n::locale_scope(
            "version-history-locale",
            version_history.locale,
            div()
                .id("version-history")
                .a11y_dialog(version_history.text)
                .aria_description(version_history_desc)
                .track_focus(&history.focus)
                .relative()
                .w_full()
                .max_w(px(512.))
                .max_h(px(560.).min(size.height - px(80.)))
                .flex()
                .flex_col()
                .gap_4()
                .rounded(radius::XL)
                .overflow_hidden()
                .p_6()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .text_color(colors.foreground)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_history(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .text_center()
                        .child(
                            div()
                                .text_base()
                                .line_height(px(24.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(version_history.text),
                        )
                        .child(
                            div()
                                .text_sm()
                                .line_height(px(20.))
                                .text_color(colors.muted_foreground)
                                .child(version_history_desc),
                        ),
                )
                .child(list)
                .children(history.error.clone().map(|error| {
                    div()
                        .id("version-history-error")
                        .a11y_status(error.clone(), true)
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(colors.destructive)
                        .child(error)
                }))
                .child(
                    div()
                        .id("version-history-close")
                        .a11y_button(close_label.text)
                        .a11y_language(close_label.locale)
                        .absolute()
                        .top(px(10.))
                        .right(px(10.))
                        .size(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(radius::CONTROL)
                        .opacity(0.7)
                        .hover(move |style| style.bg(colors.accent).opacity(1.))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| this.close_history(window, cx)))
                        .child(icon("editor/XIcon.svg", 16., colors.foreground)),
                ),
        );
        Some(
            deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("version-history-backdrop")
                        .w(size.width)
                        .h(size.height)
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(colors.scrim.opacity(0.8))
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| this.close_history(window, cx)),
                        )
                        .child(dialog),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

/// The small `outline` and `ghost` buttons.
fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    outline: bool,
    disabled: bool,
    colors: Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_3()
        .rounded(radius::CONTROL)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .text_xs()
        .line_height(px(16.))
        .font_weight(MEDIUM)
        .text_color(colors.foreground)
        .when(outline, |button| {
            button
                .border_1()
                .border_color(colors.input)
                .bg(colors.background)
        })
        .when_else(
            disabled,
            |button| button.opacity(0.5).cursor_not_allowed(),
            |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(colors.accent).text_color(colors.accent_foreground))
            },
        )
        .a11y_button(label)
        .a11y_disabled(disabled)
        .child(label)
}

/// The stored versions, newest first.
fn entries(versions: &[Value]) -> Vec<Entry> {
    let text = |row: &Value, key: &str| Arc::<str>::from(row[key].as_str().unwrap_or_default());
    let mut entries: Vec<Entry> = versions
        .iter()
        .map(|row| Entry {
            id: text(row, "id"),
            at_ms: timestamp(row["created_at"].as_str().unwrap_or_default()),
            body: text(row, "body"),
            body_format: text(row, "body_format"),
        })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at_ms));
    entries
}

fn timestamp(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value).map_or(0, |at| at.timestamp_millis())
}

/// The text as plain words, its blocks joined by " · ", cut at 160 characters.
fn preview(body: &str, format: &str) -> String {
    fn visit(node: &Value, parts: &mut String) {
        if let Some(text) = node["text"].as_str() {
            parts.push_str(text);
        }
        if let Some(children) = node["content"].as_array() {
            for child in children {
                visit(child, parts);
            }
            parts.push('\n');
        }
    }
    let text = match serde_json::from_str::<Value>(body) {
        Ok(doc) if format == "prosemirror_json" => {
            let mut parts = String::new();
            visit(&doc, &mut parts);
            parts
        }
        _ => body.to_owned(),
    };
    let collapsed = text
        .lines()
        .map(|line| crate::workspace::edit_review::plain_line(line).3)
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if collapsed.chars().count() <= PREVIEW_LENGTH {
        return collapsed;
    }
    let cut: String = collapsed.chars().take(PREVIEW_LENGTH).collect();
    format!("{}...", cut.trim_end())
}

/// Follows a parameterized live query until `cancel`, handing each snapshot to `apply`.
fn watch_rows(
    runtime: &RuntimeHandle,
    sql: &'static str,
    params: Vec<Value>,
    cancel: CancellationToken,
    cx: &mut Context<NoteView>,
    apply: impl Fn(&mut NoteView, std::result::Result<Vec<Value>, ServiceError>, &mut Context<NoteView>)
    + 'static,
) {
    let reply = runtime.watch_query(sql.into(), params);
    cx.spawn(async move |this, cx| {
        let mut watch = match async { reply?.receive().await }.await {
            Ok(watch) => watch,
            Err(error) => {
                let _ = this.update(cx, |this, cx| apply(this, Err(error), cx));
                return;
            }
        };
        while !cancel.is_cancelled() {
            let rows = watch.snapshots.borrow_and_update().rows.clone();
            let error = watch
                .terminal_error()
                .or_else(|| watch.errors.try_recv().ok());
            let terminal = error.is_some();
            let result = error.map_or_else(|| Ok(rows.to_vec()), Err);
            if this.update(cx, |this, cx| apply(this, result, cx)).is_err() || terminal {
                break;
            }
            match select(
                watch.snapshots.changed().boxed(),
                cancel.cancelled().boxed(),
            )
            .await
            {
                Either::Left((Ok(()), _)) => {}
                _ => break,
            }
        }
        let _ = watch.unsubscribe().await;
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use desktop_runtime::Profile;
    use futures::executor::block_on;

    use super::*;

    #[test]
    fn history_lists_stored_versions_newest_first() {
        block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let (runtime, ready) = RuntimeHandle::start(Profile {
                database: directory.path().join("versions.sqlite"),
            })
            .unwrap();
            ready.receive().await.unwrap();
            let rows = runtime
                .submit(|services| async move {
                    sqlx::raw_sql(
                        "INSERT INTO sessions (id, title) VALUES ('s', 'Note'), ('t', 'Other');
                         INSERT INTO session_documents (id, session_id, kind, body_format, body)
                           VALUES ('s', 's', 'note', 'prosemirror_json', '{\"type\":\"doc\"}'),
                             ('t', 't', 'note', 'markdown', '');
                         INSERT INTO session_document_versions
                           (id, document_id, session_id, body_format, body, source, created_at)
                         VALUES
                           ('older', 's', 's', 'markdown', 'First   draft', 'local', '2023-11-14T22:10:00.000Z'),
                           ('newer', 's', 's', 'prosemirror_json', '{}', 'local', '2023-11-14T22:30:00.000Z'),
                           ('elsewhere', 't', 't', 'markdown', 'Other', 'local', '2023-11-14T22:20:00.000Z');",
                    )
                    .execute(services.db.pool())
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
                    services
                        .executor
                        .execute(VERSIONS_SQL.into(), vec![json!("s")])
                        .await
                        .map_err(|error| ServiceError::Failed(error.to_string().into()))
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
            let entries = entries(&rows);
            assert_eq!(
                entries
                    .iter()
                    .map(|entry| entry.id.as_ref())
                    .collect::<Vec<_>>(),
                ["newer", "older"]
            );
            assert_eq!(
                preview(&entries[1].body, &entries[1].body_format),
                "First draft"
            );
            assert_eq!(
                preview("## Travel\n- Book the train", "markdown"),
                "Travel · Book the train"
            );
            runtime.shutdown().await.unwrap();
        });
    }
}
