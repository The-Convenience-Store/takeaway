//! The `session_proposals` inbox: memo and summary replacements proposed by chat, the CLI or
//! MCP, applied or declined from the review tab, the chat card or the note banner.

use std::sync::Arc;

use desktop_runtime::{
    CancellationToken, DocumentId, DocumentSnapshot, Result, RuntimeHandle, SaveDocument,
    ServiceError, SessionId,
};
use serde_json::{Value, json};

use crate::meeting::model::failure;

pub const MEMO: &str = "memo_replace";
pub const SUMMARY: &str = "summary_replace";

#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub id: Arc<str>,
    pub session_id: Arc<str>,
    pub kind: Arc<str>,
    pub target_id: Arc<str>,
    pub base_updated_at: Arc<str>,
    pub current: Arc<str>,
    pub proposed: Arc<str>,
    pub status: Arc<str>,
    pub source: Arc<str>,
}

impl Proposal {
    /// Anything but a memo replacement reviews as a summary.
    pub fn memo(&self) -> bool {
        self.kind.as_ref() == MEMO
    }

    fn decode(row: &Value) -> Self {
        let text = |key: &str| Arc::<str>::from(row[key].as_str().unwrap_or_default());
        Self {
            id: text("id"),
            session_id: text("session_id"),
            kind: text("kind"),
            target_id: text("target_id"),
            base_updated_at: text("base_updated_at"),
            current: text("current_markdown"),
            proposed: text("proposed_markdown"),
            status: text("status"),
            source: text("source"),
        }
    }
}

/// A chat edit's proposal, stored before the review opens.
pub struct NewProposal {
    pub id: Arc<str>,
    pub session_id: Arc<str>,
    pub kind: &'static str,
    pub target_id: Arc<str>,
    pub current: String,
    pub proposed: String,
}

/// A proposal on a locked note stays hidden until the note is revealed (`?` is the open list).
const READABLE: &str = "session_id IN (SELECT id FROM sessions WHERE locked = 0 OR id IN (SELECT value FROM json_each(?)))";

const COLUMNS: &str = "SELECT id, session_id, kind, target_id, base_updated_at, current_markdown, proposed_markdown, status, source FROM session_proposals";

async fn rows(runtime: &RuntimeHandle, sql: String, params: Vec<Value>) -> Result<Vec<Value>> {
    runtime
        .read(CancellationToken::new(), move |services| async move {
            services
                .executor
                .execute(sql, params)
                .await
                .map_err(failure)
        })?
        .receive()
        .await
}

pub async fn load(runtime: &RuntimeHandle, id: Arc<str>) -> Result<Option<Proposal>> {
    Ok(rows(
        runtime,
        format!("{COLUMNS} WHERE id = ? AND {READABLE} LIMIT 1"),
        vec![json!(id), crate::meeting::access::param()],
    )
    .await?
    .first()
    .map(Proposal::decode))
}

/// Pending proposals of one note, newest first.
pub async fn pending(runtime: &RuntimeHandle, session: Arc<str>) -> Result<Vec<Proposal>> {
    Ok(rows(
        runtime,
        format!(
            "{COLUMNS} WHERE session_id = ? AND status = 'pending' AND {READABLE} ORDER BY created_at DESC, id DESC"
        ),
        vec![json!(session), crate::meeting::access::param()],
    )
    .await?
    .iter()
    .map(Proposal::decode)
    .collect())
}

async fn target_updated_at(
    runtime: &RuntimeHandle,
    target: &str,
    session: &str,
) -> Result<Option<String>> {
    let target = if target.is_empty() { session } else { target };
    Ok(rows(
        runtime,
        "SELECT updated_at FROM session_documents WHERE id = ? AND session_id = ? AND deleted_at IS NULL LIMIT 1".into(),
        vec![json!(target), json!(session)],
    )
    .await?
    .first()
    .and_then(|row| row["updated_at"].as_str().map(str::to_owned)))
}

pub async fn persist_chat(runtime: &RuntimeHandle, proposal: NewProposal) -> Result<()> {
    let base = target_updated_at(runtime, &proposal.target_id, &proposal.session_id)
        .await?
        .unwrap_or_default();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO session_proposals (id, session_id, kind, target_id, base_updated_at, current_markdown, proposed_markdown, status, source) VALUES (?, ?, ?, ?, ?, ?, ?, 'pending', 'chat')".into(),
                    vec![
                        json!(proposal.id),
                        json!(proposal.session_id),
                        json!(proposal.kind),
                        json!(proposal.target_id),
                        json!(base),
                        json!(proposal.current),
                        json!(proposal.proposed),
                    ],
                )
                .await
                .map_err(failure)?;
            Ok(())
        })?
        .receive()
        .await
}

/// Moves a proposal from one status to another; false when it was not in `from`, so two
/// writers (an apply and a decline) can never both win.
async fn transition(
    runtime: &RuntimeHandle,
    id: Arc<str>,
    from: &'static str,
    to: &'static str,
) -> Result<bool> {
    let claimed = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "UPDATE session_proposals SET status = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ? AND status = ? RETURNING id".into(),
                    vec![json!(to), json!(id), json!(from)],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    Ok(!claimed.is_empty())
}

/// Replaces the memo or summary with the proposed
/// Markdown unless the target changed after the proposal was made. The revision checked is the
/// one the conditional save replaces, so no write in between can be overwritten.
pub async fn apply(runtime: &RuntimeHandle, id: Arc<str>) -> Result<()> {
    let proposal = load(runtime, id.clone())
        .await?
        .ok_or_else(|| failure("Proposal not found"))?;
    // Claimed before the save, so a decline arriving mid-apply finds nothing pending.
    // shortcut: a crash mid-apply leaves the row 'applying' and out of the inbox; add a startup
    // reset if that is ever seen.
    if !transition(runtime, id.clone(), "pending", APPLYING).await? {
        return match load(runtime, id).await?.map(|p| p.status) {
            Some(status) if status.as_ref() == "applied" => Ok(()),
            Some(status) => Err(failure(format!("Proposal is {status}"))),
            None => Err(failure("Proposal not found")),
        };
    }
    let saved = save(runtime, &proposal).await;
    let to = if saved.is_ok() { "applied" } else { "pending" };
    transition(runtime, id, APPLYING, to).await?;
    saved
}

const APPLYING: &str = "applying";

async fn save(runtime: &RuntimeHandle, proposal: &Proposal) -> Result<()> {
    let target = if proposal.target_id.is_empty() {
        &proposal.session_id
    } else {
        &proposal.target_id
    };
    let stored = runtime
        .load_document(
            DocumentId(target.clone()),
            Some(SessionId(proposal.session_id.clone())),
            CancellationToken::new(),
        )?
        .receive()
        .await?;
    let base = match stored {
        Some(base) => {
            if base.updated_at != proposal.base_updated_at {
                return Err(stale());
            }
            base
        }
        // A memo that was never saved: the save creates it.
        None if proposal.memo() => {
            let session = SessionId(proposal.session_id.clone());
            runtime
                .open_session(session.clone(), CancellationToken::new())?
                .receive()
                .await?
                .note
                .unwrap_or_else(|| DocumentSnapshot::unsaved_note(session))
        }
        None => return Err(failure("Summary not found")),
    };
    // Markdown can't carry tables, attachments or task ids: rebuilding from it would drop them.
    if let Some(lost) = lossy_for_markdown(&base.body) {
        return Err(failure(format!(
            "This note has {lost}, which the assistant can't edit without losing it. Nothing was changed."
        )));
    }
    // An assistant wrote it: no remote image the editor would fetch (O25).
    let mut document = crate::meeting::model::untrusted_markdown_document(&proposal.proposed)?;
    // Its checkboxes are the note's own tasks again, so the page keeps their rows.
    if let Ok(before) = serde_json::from_str::<Value>(&base.body) {
        crate::editor::tasks::carry_task_ids(&before, &mut document, false);
    }
    let body: Arc<str> = document.to_string().into();
    let saved = runtime
        .replace_document(SaveDocument {
            base,
            body: body.clone(),
        })?
        .receive()
        .await
        .map_err(|error| match error {
            ServiceError::Conflict => stale(),
            error => error,
        })?;
    crate::editor::tasks::mirror_after_save(runtime, &saved, &body).await;
    Ok(())
}

/// Whether a task node holds anything beyond what an edit carries over: its ids, its status and
/// whether it is ticked.
fn task_has_other_details(node: &Value) -> bool {
    node["attrs"].as_object().is_some_and(|attrs| {
        attrs.iter().any(|(key, value)| {
            !matches!(key.as_str(), "taskId" | "taskItemId" | "status" | "checked")
                && !value.is_null()
        })
    })
}

/// What in the stored document a rebuild from Markdown would lose, if anything. Only the nodes
/// and marks Markdown round-trips are allowed. A body that isn't ProseMirror JSON is left alone.
fn lossy_for_markdown(body: &str) -> Option<&'static str> {
    fn walk(node: &Value, in_item: bool) -> Option<&'static str> {
        let attr = |name: &str| {
            node["attrs"][name]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        };
        match node["type"].as_str()? {
            "doc" | "paragraph" | "heading" | "text" | "hardBreak" | "bulletList" | "listItem"
            | "blockquote" | "codeBlock" | "horizontalRule" | "taskList" => {}
            // Markdown can't hold a nested list that starts past 1: it folds into its parent.
            "orderedList" if in_item && node["attrs"]["start"].as_i64().is_some_and(|n| n != 1) => {
                return Some("a numbered sublist that doesn't start at 1");
            }
            "orderedList" => {}
            // A task's id, state and assignee survive an edit: the rewrite carries them over by
            // the task's text. Anything else on the node would be lost.
            "taskItem" if task_has_other_details(node) => {
                return Some("a task with details Markdown can't hold");
            }
            "taskItem" => {}
            // The rebuild drops images: the assistant's Markdown may not fetch any (O25).
            "image" if attr("attachmentId") => return Some("an attached image"),
            "image" => return Some("an image"),
            "table" => return Some("a table"),
            "fileAttachment" => return Some("an attached file"),
            _ => return Some("content of a kind Markdown can't hold"),
        }
        let marks = node["marks"].as_array().into_iter().flatten();
        let mut count = 0;
        let mut link = false;
        for mark in marks {
            // Strikethrough has no Markdown writer here yet; a link under another mark loses
            // its address on the way back.
            if !matches!(
                mark["type"].as_str(),
                Some("bold" | "italic" | "code" | "link")
            ) {
                return Some("formatting Markdown can't hold");
            }
            count += 1;
            link |= mark["type"] == "link";
        }
        if link && count > 1 {
            return Some("a link inside other formatting");
        }
        let in_item = in_item || matches!(node["type"].as_str(), Some("listItem" | "taskItem"));
        node["content"]
            .as_array()?
            .iter()
            .find_map(|child| walk(child, in_item))
    }
    walk(&serde_json::from_str::<Value>(body).ok()?, false)
}

fn stale() -> ServiceError {
    failure("This proposal is stale. The meeting changed after it was created.")
}

/// Only a pending proposal changes.
pub async fn decline(runtime: &RuntimeHandle, id: Arc<str>) -> Result<()> {
    transition(runtime, id, "pending", "declined").await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting::store::statement;

    async fn sql(runtime: &RuntimeHandle, sql: &'static str) {
        runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute_transaction(vec![statement(sql, vec![], None)])
                    .await
                    .map_err(failure)
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn apply_replaces_the_target_once_and_refuses_stale_or_declined_proposals() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("proposals.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('d', 's', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Old"}]}]}', '2026-11-01T00:00:00.000Z')"#).await;
        let propose = |id: &'static str| NewProposal {
            id: id.into(),
            session_id: "s".into(),
            kind: SUMMARY,
            target_id: "d".into(),
            current: "Old".into(),
            proposed: format!("New from {id}"),
        };
        persist_chat(&runtime, propose("p1")).await.unwrap();
        persist_chat(&runtime, propose("p2")).await.unwrap();
        persist_chat(&runtime, propose("p3")).await.unwrap();
        assert_eq!(pending(&runtime, "s".into()).await.unwrap().len(), 3);

        decline(&runtime, "p3".into()).await.unwrap();
        apply(&runtime, "p1".into()).await.unwrap();
        // Applying twice is a no-op, like a chat card and its tool both applying.
        apply(&runtime, "p1".into()).await.unwrap();
        let stale = apply(&runtime, "p2".into()).await.unwrap_err().to_string();
        assert!(stale.contains("stale"), "{stale}");
        let declined = apply(&runtime, "p3".into()).await.unwrap_err().to_string();
        assert_eq!(declined, "Proposal is declined");

        let body = rows(
            &runtime,
            "SELECT body FROM session_documents WHERE id = 'd'".into(),
            vec![],
        )
        .await
        .unwrap()[0]["body"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(body.contains("New from p1"), "{body}");
        let left = pending(&runtime, "s".into()).await.unwrap();
        assert_eq!(
            left.iter().map(|p| p.id.as_ref()).collect::<Vec<_>>(),
            ["p2"]
        );
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_note_markdown_cannot_hold_is_refused_untouched_and_a_plain_one_still_applies() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("lossy.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        let table = r#"{"type":"doc","content":[{"type":"table","content":[]}]}"#;
        let task = r#"{"type":"doc","content":[{"type":"taskList","content":[{"type":"taskItem","attrs":{"taskId":"t-1","checked":false,"dueAt":"2026-12-24"},"content":[{"type":"paragraph","content":[{"type":"text","text":"Send"}]}]}]}]}"#;
        let plain = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Old","marks":[{"type":"bold"}]}]}]}"#;
        for (id, body) in [("table", table), ("task", task), ("plain", plain)] {
            let insert = format!(
                "INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('{id}', 's', 'summary', 'S', '{body}', '2026-11-01T00:00:00.000Z')"
            );
            sql(&runtime, Box::leak(insert.into_boxed_str())).await;
            persist_chat(
                &runtime,
                NewProposal {
                    id: id.into(),
                    session_id: "s".into(),
                    kind: SUMMARY,
                    target_id: id.into(),
                    current: "Old".into(),
                    proposed: "New".into(),
                },
            )
            .await
            .unwrap();
        }
        for (id, body) in [("table", table), ("task", task)] {
            let error = apply(&runtime, id.into()).await.unwrap_err().to_string();
            assert!(error.contains("Nothing was changed"), "{error}");
            let stored = rows(
                &runtime,
                format!("SELECT body FROM session_documents WHERE id = '{id}'"),
                vec![],
            )
            .await
            .unwrap();
            assert_eq!(stored[0]["body"].as_str().unwrap(), body);
        }
        apply(&runtime, "plain".into()).await.unwrap();
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_decline_during_apply_leaves_exactly_one_final_state() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("race.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        let status = |id: &'static str| {
            let runtime = runtime.clone();
            async move { load(&runtime, id.into()).await.unwrap().unwrap().status }
        };
        let body = |doc: &'static str| {
            let runtime = runtime.clone();
            async move {
                rows(
                    &runtime,
                    format!("SELECT body FROM session_documents WHERE id = '{doc}'"),
                    vec![],
                )
                .await
                .unwrap()[0]["body"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };

        // An apply holding its claim: the decline finds nothing pending and changes nothing.
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('held', 's', 'summary', 'Summary', '{"type":"doc","content":[]}', '2026-11-01T00:00:00.000Z')"#).await;
        persist_chat(
            &runtime,
            NewProposal {
                id: "held".into(),
                session_id: "s".into(),
                kind: SUMMARY,
                target_id: "held".into(),
                current: String::new(),
                proposed: "Applied".into(),
            },
        )
        .await
        .unwrap();
        assert!(
            transition(&runtime, "held".into(), "pending", APPLYING)
                .await
                .unwrap()
        );
        decline(&runtime, "held".into()).await.unwrap();
        assert_eq!(status("held").await.as_ref(), APPLYING);
        let refused = apply(&runtime, "held".into())
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(refused, "Proposal is applying");

        // Racing for real: whichever wins, the row and the document agree.
        for round in ["r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8"] {
            sql(&runtime, Box::leak(format!(r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('{round}', 's', 'summary', 'Summary', '{{"type":"doc","content":[]}}', '2026-11-01T00:00:00.000Z')"#).into_boxed_str())).await;
            persist_chat(
                &runtime,
                NewProposal {
                    id: round.into(),
                    session_id: "s".into(),
                    kind: SUMMARY,
                    target_id: round.into(),
                    current: String::new(),
                    proposed: format!("Won {round}"),
                },
            )
            .await
            .unwrap();
            let (applied, _) = tokio::join!(
                apply(&runtime, round.into()),
                decline(&runtime, round.into())
            );
            let changed = body(round).await.contains("Won");
            match status(round).await.as_ref() {
                "applied" => assert!(applied.is_ok() && changed, "{round}"),
                "declined" => assert!(applied.is_err() && !changed, "{round}"),
                other => panic!("{round} ended {other}"),
            }
        }
    }
    fn guard_p(text: &str) -> Value {
        json!({"type":"paragraph","content":[{"type":"text","text":text}]})
    }

    fn guard_doc(content: Vec<Value>) -> String {
        json!({"type":"doc","content":content}).to_string()
    }

    fn guard_marked(marks: Value) -> String {
        guard_doc(vec![
            json!({"type":"paragraph","content":[{"type":"text","text":"x","marks":marks}]}),
        ])
    }

    fn guard_nested(start: i64) -> String {
        let item = |content: Vec<Value>| json!({"type":"listItem","content":content});
        guard_doc(vec![
            json!({"type":"orderedList","attrs":{"start":1},"content":[item(vec![
                guard_p("a"),
                json!({"type":"orderedList","attrs":{"start":start},"content":[item(vec![guard_p("b")])]}),
            ])]}),
        ])
    }

    fn guard_link() -> Value {
        json!({"type":"link","attrs":{"href":"https://example.com"}})
    }

    #[test]
    fn the_guard_refuses_strikethrough() {
        assert!(lossy_for_markdown(&guard_marked(json!([{"type":"strike"}]))).is_some());
    }

    #[test]
    fn the_guard_refuses_a_link_inside_other_formatting_but_not_a_lone_link() {
        assert!(
            lossy_for_markdown(&guard_marked(json!([{"type":"bold"}, guard_link()]))).is_some()
        );
        assert!(lossy_for_markdown(&guard_marked(json!([guard_link()]))).is_none());
        assert!(
            lossy_for_markdown(&guard_marked(json!([{"type":"bold"},{"type":"italic"}]))).is_none()
        );
    }

    #[test]
    fn the_guard_refuses_an_image() {
        let image = json!({"type":"image","attrs":{"src":"a.png"}});
        assert!(lossy_for_markdown(&guard_doc(vec![image])).is_some());
    }

    #[test]
    fn the_guard_refuses_a_nested_numbered_list_that_starts_past_one() {
        assert!(lossy_for_markdown(&guard_nested(5)).is_some());
        assert!(lossy_for_markdown(&guard_nested(1)).is_none());
        // The same list inside a checklist item.
        let in_task = |start: i64| {
            guard_doc(vec![
                json!({"type":"taskList","content":[{"type":"taskItem","content":[
                    guard_p("a"),
                    json!({"type":"orderedList","attrs":{"start":start},"content":[{"type":"listItem","content":[guard_p("b")]}]}),
                ]}]}),
            ])
        };
        assert!(lossy_for_markdown(&in_task(5)).is_some());
        assert!(lossy_for_markdown(&in_task(1)).is_none());
    }

    async fn start(name: &str) -> (RuntimeHandle, tempfile::TempDir) {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join(format!("{name}.sqlite")),
        })
        .unwrap();
        ready.receive().await.unwrap();
        (runtime, directory)
    }

    async fn summary_base(
        runtime: &RuntimeHandle,
        session: &str,
        document: &str,
    ) -> DocumentSnapshot {
        runtime
            .load_document(
                DocumentId(document.into()),
                Some(SessionId(session.into())),
                CancellationToken::new(),
            )
            .unwrap()
            .receive()
            .await
            .unwrap()
            .unwrap()
    }

    /// The Action items page's rows for the notes this person may see.
    async fn page(runtime: &RuntimeHandle, open: &str) -> Vec<Value> {
        let mut found = rows(
            runtime,
            super::super::action_items::ITEMS_SQL.into(),
            vec![json!(open)],
        )
        .await
        .unwrap();
        found.sort_by_key(|row| row["text"].as_str().unwrap_or_default().to_owned());
        found
    }

    const FOLLOW_UPS: &str = "# Next Steps\n\n- [ ] Riya will send the deck by Friday\n- [ ] मोहन बजट भेजेगा\n- Next meeting is on Tuesday\n";

    /// AI Markdown in, the note saved, the follow-ups on the Action items page, one ticked there
    /// and in the note, and then "make it shorter" still applies and keeps what the page knows.
    #[tokio::test]
    async fn ai_follow_ups_reach_the_action_items_page_and_survive_a_tick_and_a_shorter_rewrite() {
        use crate::editor::tasks::{InboxEdit, apply_inbox_edit};
        let (runtime, _directory) = start("end-to-end").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('d', 's', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph"}]}', '2026-11-01T00:00:00.000Z')"#).await;

        // The summary is saved, and its two checkboxes are on the page; the plain bullet is not.
        let base = summary_base(&runtime, "s", "d").await;
        crate::meeting::ai::save_summary(&runtime, base, FOLLOW_UPS)
            .await
            .unwrap();
        let items = page(&runtime, "[]").await;
        let texts: Vec<_> = items
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            ["Riya will send the deck by Friday", "मोहन बजट भेजेगा"]
        );
        let riya = items[0]["id"].as_str().unwrap().to_owned();
        let mohan = items[1]["id"].as_str().unwrap().to_owned();

        // Assigned and ticked on the page: the note's own task is ticked too.
        apply_inbox_edit(
            &runtime,
            riya.clone(),
            InboxEdit::Assignee("person-1".into()),
        )
        .await
        .unwrap();
        apply_inbox_edit(&runtime, riya.clone(), InboxEdit::Done(true))
            .await
            .unwrap();
        let stored = rows(
            &runtime,
            "SELECT body FROM session_documents WHERE id = 'd'".into(),
            vec![],
        )
        .await
        .unwrap();
        let note: Value = serde_json::from_str(stored[0]["body"].as_str().unwrap()).unwrap();
        let ticked = crate::editor::tasks::extract(&note);
        let task = ticked.iter().find(|task| task.id == riya).unwrap();
        assert_eq!(task.status, "done");
        assert!(
            stored[0]["body"]
                .as_str()
                .unwrap()
                .contains(r#""checked":true"#)
        );

        // "Make the summary shorter": the assistant drops the bullet and keeps both tasks.
        persist_chat(
            &runtime,
            NewProposal {
                id: "shorter".into(),
                session_id: "s".into(),
                kind: SUMMARY,
                target_id: "d".into(),
                current: FOLLOW_UPS.into(),
                proposed:
                    "# Next Steps\n\n- [x] Riya will send the deck by Friday\n- [ ] मोहन बजट भेजेगा\n"
                        .into(),
            },
        )
        .await
        .unwrap();
        apply(&runtime, "shorter".into()).await.unwrap();
        let after = page(&runtime, "[]").await;
        assert_eq!(after.len(), 2, "{after:?}");
        let by_id = |id: &str| after.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(by_id(&riya)["assignee_human_id"], "person-1");
        assert_eq!(by_id(&riya)["status"], "done");
        assert_eq!(by_id(&mohan)["status"], "todo");

        // A mirror that cannot run leaves the saved note as it is.
        let saved = summary_base(&runtime, "s", "d").await;
        let before = saved.body.clone();
        crate::editor::tasks::mirror_after_save(&runtime, &saved, "not a document").await;
        assert_eq!(summary_base(&runtime, "s", "d").await.body, before);
        assert_eq!(page(&runtime, "[]").await.len(), 2);
        runtime.shutdown().await.unwrap();
    }

    /// The page and the agents see a note's tasks only when they may see the note.
    #[tokio::test]
    async fn a_locked_notes_tasks_stay_off_the_page_until_it_is_opened() {
        let (runtime, _directory) = start("locked-tasks").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title, locked) VALUES ('hidden', 'Private', 1)",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('dh', 'hidden', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph"}]}', '2026-11-01T00:00:00.000Z')"#).await;
        let base = summary_base(&runtime, "hidden", "dh").await;
        crate::meeting::ai::save_summary(&runtime, base, FOLLOW_UPS)
            .await
            .unwrap();
        // Written, so it shows once the note is opened; hidden until then.
        let all = rows(
            &runtime,
            "SELECT id FROM action_items WHERE deleted_at IS NULL".into(),
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(all.len(), 2);
        assert!(
            page(&runtime, "[]").await.is_empty(),
            "a locked note's tasks are not on the page"
        );
        assert_eq!(page(&runtime, r#"["hidden"]"#).await.len(), 2);
        let refused = runtime
            .read(CancellationToken::new(), |services| async move {
                Ok(
                    takeaway_agent_access::readable(services.db.pool(), "hidden", "[]")
                        .await
                        .is_err(),
                )
            })
            .unwrap()
            .receive()
            .await
            .unwrap();
        assert!(refused, "agents cannot read a locked note or its tasks");
        runtime.shutdown().await.unwrap();
    }

    /// A task with an id, a status and a tick is carried through an edit; one with anything else
    /// on it is still refused untouched.
    #[tokio::test]
    async fn a_task_with_its_ids_can_be_edited_and_one_with_other_details_cannot() {
        let (runtime, _directory) = start("guard-tasks").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        let plain = r#"{"type":"doc","content":[{"type":"taskList","content":[{"type":"taskItem","attrs":{"taskId":"t-1","taskItemId":"i-1","status":"in_progress","checked":false},"content":[{"type":"paragraph","content":[{"type":"text","text":"Send"}]}]}]}]}"#;
        let due = plain.replace(
            r#""checked":false"#,
            r#""checked":false,"dueAt":"2026-12-24""#,
        );
        for (id, body) in [("plain", plain.to_owned()), ("due", due)] {
            let insert = format!(
                "INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('{id}', 's', 'summary', 'S', '{body}', '2026-11-01T00:00:00.000Z')"
            );
            sql(&runtime, Box::leak(insert.into_boxed_str())).await;
            persist_chat(
                &runtime,
                NewProposal {
                    id: id.into(),
                    session_id: "s".into(),
                    kind: SUMMARY,
                    target_id: id.into(),
                    current: "Send".into(),
                    proposed: "- [ ] Send\n- A new bullet".into(),
                },
            )
            .await
            .unwrap();
        }
        apply(&runtime, "plain".into()).await.unwrap();
        let stored = rows(
            &runtime,
            "SELECT body FROM session_documents WHERE id = 'plain'".into(),
            vec![],
        )
        .await
        .unwrap();
        let body = stored[0]["body"].as_str().unwrap();
        // The same task, with its ids and its in-progress status, now beside a plain bullet.
        assert!(
            body.contains(r#""taskId":"t-1""#) && body.contains("in_progress"),
            "{body}"
        );
        let error = apply(&runtime, "due".into()).await.unwrap_err().to_string();
        assert!(error.contains("Nothing was changed"), "{error}");
        runtime.shutdown().await.unwrap();
    }

    async fn completed_at(runtime: &RuntimeHandle, id: &str) -> Value {
        rows(
            runtime,
            "SELECT completed_at FROM action_items WHERE id = ?".into(),
            vec![json!(id)],
        )
        .await
        .unwrap()[0]["completed_at"]
            .clone()
    }

    /// The AI's save returns, the person ticks an item, and only then does the earlier mirror run.
    #[tokio::test]
    async fn a_late_mirror_does_not_overwrite_what_a_newer_save_wrote() {
        use crate::editor::tasks::{InboxEdit, apply_inbox_edit, sync_now};
        let (runtime, _directory) = start("late-mirror").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('d', 's', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph"}]}', '2026-11-01T00:00:00.000Z')"#).await;
        let base = summary_base(&runtime, "s", "d").await;
        let first = crate::meeting::ai::save_summary(&runtime, base, FOLLOW_UPS)
            .await
            .unwrap();
        let riya = page(&runtime, "[]").await[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        apply_inbox_edit(&runtime, riya.clone(), InboxEdit::Done(true))
            .await
            .unwrap();
        // The earlier mirror, run late with the body of the first save.
        sync_now(&runtime, &first, &first.body).await.unwrap();
        let after = page(&runtime, "[]").await;
        assert_eq!(
            after.iter().find(|row| row["id"] == riya.as_str()).unwrap()["status"],
            "done"
        );
        runtime.shutdown().await.unwrap();
    }

    /// Regenerating a summary keeps the rows of follow-ups it writes again, and the person's ticks.
    #[tokio::test]
    async fn a_regenerated_summary_keeps_its_follow_up_rows_and_ticks() {
        use crate::editor::tasks::{InboxEdit, apply_inbox_edit};
        let (runtime, _directory) = start("regenerate").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('d', 's', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph"}]}', '2026-11-01T00:00:00.000Z')"#).await;
        let base = summary_base(&runtime, "s", "d").await;
        crate::meeting::ai::save_summary(&runtime, base, FOLLOW_UPS)
            .await
            .unwrap();
        let items = page(&runtime, "[]").await;
        let riya = items[0]["id"].as_str().unwrap().to_owned();
        apply_inbox_edit(
            &runtime,
            riya.clone(),
            InboxEdit::Assignee("person-1".into()),
        )
        .await
        .unwrap();
        apply_inbox_edit(&runtime, riya.clone(), InboxEdit::Done(true))
            .await
            .unwrap();
        // Generated again: the AI writes the same follow-up unticked, and one more.
        let base = summary_base(&runtime, "s", "d").await;
        let again =
            "# Next Steps\n\n- [ ] Riya will send the deck by Friday\n- [ ] Priya books the room\n";
        crate::meeting::ai::save_summary(&runtime, base, again)
            .await
            .unwrap();
        let after = page(&runtime, "[]").await;
        let texts: Vec<_> = after
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            ["Priya books the room", "Riya will send the deck by Friday"]
        );
        let kept = after
            .iter()
            .find(|row| row["id"] == riya.as_str())
            .expect("the same row");
        assert_eq!(kept["status"], "done", "a ticked item stays ticked");
        assert_eq!(kept["assignee_human_id"], "person-1");
        runtime.shutdown().await.unwrap();
    }

    /// When the assistant's tick marks an item done or open, the row's date follows.
    #[tokio::test]
    async fn the_done_date_follows_the_assistants_tick() {
        let (runtime, _directory) = start("completed").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('d', 's', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph"}]}', '2026-11-01T00:00:00.000Z')"#).await;
        let base = summary_base(&runtime, "s", "d").await;
        crate::meeting::ai::save_summary(&runtime, base, FOLLOW_UPS)
            .await
            .unwrap();
        let riya = page(&runtime, "[]").await[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(completed_at(&runtime, &riya).await.is_null());
        for (round, ticked) in [("done", "x"), ("open", " ")] {
            persist_chat(
                &runtime,
                NewProposal {
                    id: round.into(),
                    session_id: "s".into(),
                    kind: SUMMARY,
                    target_id: "d".into(),
                    current: String::new(),
                    proposed: format!("# Next Steps\n\n- [{ticked}] Riya will send the deck by Friday\n- [ ] मोहन बजट भेजेगा\n"),
                },
            )
            .await
            .unwrap();
            apply(&runtime, round.into()).await.unwrap();
            let date = completed_at(&runtime, &riya).await;
            assert_eq!(date.is_string(), ticked == "x", "{round}: {date}");
        }
        runtime.shutdown().await.unwrap();
    }

    /// Writes within ten minutes add no version on their own, so an AI write has to keep
    /// what it replaces.
    #[tokio::test]
    async fn an_ai_write_keeps_the_text_it_replaces_even_minutes_after_the_last_version() {
        let (runtime, _directory) = start("kept-version").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('d', 's', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"First draft"}]}]}', '2026-11-01T00:00:00.000Z')"#).await;
        // The person's first correction stores the AI original; the second stores nothing.
        sql(&runtime, r#"UPDATE session_documents SET body = '{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Fix one"}]}]}' WHERE id = 'd'"#).await;
        sql(&runtime, r#"UPDATE session_documents SET body = '{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Fix two"}]}]}' WHERE id = 'd'"#).await;
        let kept = |text: &'static str| {
            let runtime = runtime.clone();
            async move {
                rows(
                    &runtime,
                    "SELECT body FROM session_document_versions WHERE document_id = 'd'".into(),
                    vec![],
                )
                .await
                .unwrap()
                .iter()
                .any(|row| row["body"].as_str().unwrap().contains(text))
            }
        };

        let base = summary_base(&runtime, "s", "d").await;
        crate::meeting::ai::save_summary(&runtime, base, "Regenerated")
            .await
            .unwrap();
        assert!(kept("Fix two").await, "regenerate lost the corrected text");

        persist_chat(
            &runtime,
            NewProposal {
                id: "p".into(),
                session_id: "s".into(),
                kind: SUMMARY,
                target_id: "d".into(),
                current: "Regenerated".into(),
                proposed: "Tidied by chat".into(),
            },
        )
        .await
        .unwrap();
        apply(&runtime, "p".into()).await.unwrap();
        assert!(kept("Regenerated").await, "apply lost the replaced text");
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn an_ai_write_adds_nothing_when_it_fails_and_keeps_at_most_fifty() {
        let (runtime, _directory) = start("kept-cap").await;
        sql(
            &runtime,
            "INSERT INTO sessions (id, title) VALUES ('s', 'Sync')",
        )
        .await;
        sql(&runtime, r#"INSERT INTO session_documents (id, session_id, kind, title, body, updated_at) VALUES ('d', 's', 'summary', 'Summary', '{"type":"doc","content":[{"type":"paragraph"}]}', '2026-11-01T00:00:00.000Z')"#).await;
        sql(&runtime, "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50) INSERT INTO session_document_versions (id, document_id, session_id, body_format, body, source, created_at) SELECT 'v' || i, 'd', 's', 'prosemirror_json', 'old ' || i, 'local', '2026-01-01T00:00:00.000Z' FROM n").await;
        let count = || async {
            rows(
                &runtime,
                "SELECT id FROM session_document_versions".into(),
                vec![],
            )
            .await
            .unwrap()
            .len()
        };
        let stale = summary_base(&runtime, "s", "d").await;
        sql(
            &runtime,
            "UPDATE session_documents SET updated_at = '2026-11-02T00:00:00.000Z'",
        )
        .await;
        sql(
            &runtime,
            "DELETE FROM session_document_versions WHERE id = 'v1'",
        )
        .await;
        assert!(
            crate::meeting::ai::save_summary(&runtime, stale, "Lost race")
                .await
                .is_err()
        );
        assert_eq!(count().await, 49, "a refused write kept a copy");
        sql(&runtime, "INSERT INTO session_document_versions (id, document_id, session_id, body_format, body, source, created_at) VALUES ('v1', 'd', 's', 'prosemirror_json', 'old 1', 'local', '2026-01-01T00:00:00.000Z')").await;
        let base = summary_base(&runtime, "s", "d").await;
        crate::meeting::ai::save_summary(&runtime, base, "Regenerated")
            .await
            .unwrap();
        assert_eq!(count().await, 50);
        runtime.shutdown().await.unwrap();
    }
}
