//! The open note's details: what the header and summary tabs show, and the watch that keeps it
//! live. A locked note's bodies stay unread until it is revealed.

use std::sync::Arc;

use desktop_runtime::SessionId;
use gpui::Context;
use serde_json::Value;

use super::{Details, NoteView, folder_label, summary_ids};
use crate::{
    application::lock::{NoteAccess, note_access},
    workspace::resource_list::Glyph,
};

impl NoteView {
    pub(super) fn apply_details(&mut self, row: &Value) {
        let summaries: Vec<Value> = row["summaries"]
            .as_str()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        // A deleted summary's editor has nothing left to show or save.
        self.summary_editors.retain(|id, _| {
            summaries
                .iter()
                .any(|row| row["id"].as_str() == Some(id.0.as_ref()))
        });
        let visible = summary_ids(&summaries, &SessionId("".into()), false);
        let summary_meta = summaries
            .iter()
            .filter_map(|row| {
                let text = |key: &str| Arc::<str>::from(row[key].as_str().unwrap_or_default());
                Some((
                    row["id"].as_str()?.into(),
                    (text("title"), text("template_id")),
                ))
            })
            .collect();
        let event = row["event_json"]
            .as_str()
            .and_then(|event| serde_json::from_str::<Value>(event).ok())
            .unwrap_or_default();
        let memo = row["memo"]
            .as_str()
            .and_then(|memo| serde_json::from_str::<Value>(memo).ok())
            .unwrap_or_default();
        let folder_path: Arc<str> = row["folder_path"].as_str().unwrap_or_default().into();
        self.details = Details {
            folder_icon: (!folder_path.is_empty()).then(|| {
                row["folder_icon"]
                    .as_str()
                    .map_or_else(Glyph::folder_default, Glyph::folder)
            }),
            folder_path,
            memo: (
                memo["body"].as_str().unwrap_or_default().to_owned(),
                memo["body_format"].as_str().unwrap_or_default().to_owned(),
            ),
            summary_meta,
            event_text: format!(
                "{} {}",
                event["title"].as_str().unwrap_or_default(),
                event["description"].as_str().unwrap_or_default()
            ),
            participants: event["participants"].as_array().map_or(0, Vec::len),
            is_welcome: Some(event["tracking_id"].as_str() == Some("takeaway-onboarding-demo-v1")),
            lock_row: self.details.lock_row,
            folder: folder_label(row["folder_path"].as_str().unwrap_or_default()),
            event_ended: row["event_json"]
                .as_str()
                .and_then(|event| serde_json::from_str::<Value>(event).ok())
                .and_then(|event| {
                    chrono::DateTime::parse_from_rfc3339(event["ended_at"].as_str()?).ok()
                })
                .is_some_and(|ended| ended <= chrono::Utc::now()),
            metadata_json: row["metadata_json"].as_str().unwrap_or_default().to_owned(),
            has_transcript: row["has_transcript"].as_i64().unwrap_or(0) != 0
                || row["has_transcript"].as_bool().unwrap_or(false),
            summaries: summaries
                .into_iter()
                .filter(|row| {
                    row["id"]
                        .as_str()
                        .is_some_and(|id| visible.iter().any(|visible| visible.as_ref() == id))
                })
                .filter_map(|row| serde_json::from_value(row).ok())
                .collect(),
        };
    }
}

/// The note whose details watch must start without reading bodies, while it is locked (or its
/// lock state is still unknown).
pub(super) fn gated(id: &SessionId, cx: &gpui::App) -> Option<SessionId> {
    (note_access(id, cx) != NoteAccess::Open).then(|| id.clone())
}

impl NoteView {
    /// Keeps the header's lock row current, and restarts a watch that started while the note was
    /// locked once it is revealed, so its bodies load then.
    pub(super) fn refresh_details_lock(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self
            .current
            .as_ref()
            .map(|session| session.summary.id.clone())
        else {
            return;
        };
        self.details.lock_row = crate::workspace::note_lock::menu_row(&id, cx);
        if self.details_gated.as_ref() == Some(&id) && note_access(&id, cx) == NoteAccess::Open {
            self.watch_details(id, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use desktop_runtime::{RuntimeHandle, ServiceError};
    use gpui::TestAppContext;
    use serde_json::{Value, json};

    use super::*;

    fn execute(runtime: &RuntimeHandle, sql: &'static str, params: Vec<Value>) -> Vec<Value> {
        let reply = runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(sql.into(), params)
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            })
            .unwrap();
        futures::executor::block_on(reply.receive()).unwrap()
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

    /// A locked note's details read no memo or summary bodies; revealing it loads them.
    #[gpui::test]
    fn a_locked_notes_details_load_no_bodies_until_it_is_revealed(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let open =
            futures::executor::block_on(runtime.create_note("Locked".into()).unwrap().receive())
                .unwrap();
        let id = open.summary.id.clone();
        let body = json!({"type": "doc", "content": [
            {"type": "heading", "attrs": {"level": 1}, "content": [{"type": "text", "text": "Locked"}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "Secret body"}]}
        ]})
        .to_string();
        execute(
            &runtime,
            "INSERT INTO session_documents (id, session_id, kind, title, body_format, body, sort_order)
             VALUES ('summary-1', ?, 'summary', '', 'prosemirror_json', ?, 0)",
            vec![json!(id), json!(body)],
        );
        cx.update(|cx| {
            crate::application::lock::install_for_test(
                runtime.clone(),
                [id.clone()].into_iter().collect(),
                cx,
            );
        });
        cx.update(crate::ui::theme::UiFonts::init);
        let (note, cx) =
            cx.add_window_view(|window, cx| NoteView::new(runtime.clone(), window, cx));
        note.update(cx, |note, cx| note.open(id.clone(), cx));
        settle(cx, |cx| {
            !note.read_with(cx, |note, _| note.details_pending())
        });
        note.read_with(cx, |note, _| {
            assert_eq!(
                note.details.memo.0, "",
                "a locked note's memo body is not loaded"
            );
            assert!(
                note.details
                    .summaries
                    .iter()
                    .all(|summary| summary.body.is_empty()),
                "a locked note's summary bodies are not loaded"
            );
        });
        note.update(cx, |_, cx| {
            crate::application::lock::note_lock_changed(id.clone(), false, cx)
        });
        settle(cx, |cx| {
            note.read_with(cx, |note, _| {
                note.details
                    .summaries
                    .iter()
                    .any(|summary| summary.body.contains("Secret body"))
            })
        });
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
