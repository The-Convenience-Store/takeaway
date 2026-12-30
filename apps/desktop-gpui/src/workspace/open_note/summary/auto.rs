//! Notes that write themselves, and those made while the plan's hours were out, which the whole
//! transcript rewrites.

use desktop_runtime::{DocumentId, Result, RuntimeHandle, SessionId};
use gpui::Context;
use serde_json::{Value, json};

use super::{MIN_CHARACTERS, MIN_WORDS};
use super::{SummaryEvent, SummaryJobs, SummaryTrigger, load_model, transcript_counts};
use crate::meeting::model::failure;
use crate::meeting::upload::UploadEvent;

/// What an uploaded or imported transcript leads to.
#[derive(Debug, PartialEq)]
pub(super) enum AutoSummary {
    Generate,
    Skip,
    /// The "No clean notes this time" warning, with its reason.
    TooShort(String),
}

/// The enhancer after a transcript lands, from audio or a subtitle file: only for an empty
/// summary (`if_empty`). Without a usable model, or (`if_empty`)
/// with a summary that has content, nothing is generated.
pub(super) async fn auto_summary(
    runtime: &RuntimeHandle,
    session: SessionId,
    if_empty: bool,
    hosted_access: bool,
) -> Result<AutoSummary> {
    due(runtime, session, if_empty, if_empty, hosted_access).await
}

/// `auto_summary`, where notes for part of a transcript don't wait for all of it.
async fn due(
    runtime: &RuntimeHandle,
    session: SessionId,
    if_empty: bool,
    whole: bool,
    hosted_access: bool,
) -> Result<AutoSummary> {
    let model = load_model(runtime)?.receive().await?;
    if !model.configured || (model.hosted && !hosted_access) {
        return Ok(AutoSummary::Skip);
    }
    if if_empty {
        let id = session.clone();
        let rows = runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "SELECT s.title, d.body FROM session_documents d JOIN sessions s ON s.id = d.session_id
                         WHERE d.session_id = ?1 AND d.kind IN ('summary', 'template_output') AND d.deleted_at IS NULL \
                         UNION ALL SELECT NULL, NULL FROM app_settings WHERE id = 'capture_lifecycle_pending:' || ?1"
                            .into(),
                        vec![json!(id)],
                    )
                    .await
                    .map_err(failure)
            })?
            .receive()
            .await?;
        let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
        if rows.iter().any(|row| {
            (whole && row["title"].is_null())
                || super::super::summary_has_content(&text(row, "body"), &text(row, "title"))
        }) {
            return Ok(AutoSummary::Skip);
        }
    }
    let (transcripts, words, characters) = transcript_counts(runtime, session).await?;
    // The skip reasons.
    Ok(if transcripts == 0 || words == 0 {
        AutoSummary::Skip
    } else if words < MIN_WORDS || characters < MIN_CHARACTERS {
        AutoSummary::TooShort("Not enough was said to write notes.".to_owned())
    } else {
        AutoSummary::Generate
    })
}

/// Records the notes just written from part of a transcript.
pub(super) async fn remember(
    runtime: &RuntimeHandle,
    session: &SessionId,
    document: &DocumentId,
    body: &str,
) -> Result<()> {
    let key = format!("partial_notes:{}", session.0);
    let marker = json!({"document": document, "body": body}).to_string();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "INSERT OR REPLACE INTO app_settings (id, value_json) VALUES (?, ?)".into(),
                    vec![json!(key), json!(marker)],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    Ok(())
}

/// The notes written from part of this session's transcript, and whether they are still as
/// written.
pub(super) async fn partial_notes(
    runtime: &RuntimeHandle,
    session: SessionId,
) -> Result<Option<(DocumentId, bool)>> {
    let rows = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "SELECT json_extract(a.value_json, '$.document') AS document, \
                     d.body = json_extract(a.value_json, '$.body') AS untouched \
                     FROM app_settings a LEFT JOIN session_documents d \
                     ON d.id = json_extract(a.value_json, '$.document') AND d.deleted_at IS NULL \
                     WHERE a.id = 'partial_notes:' || ?"
                        .into(),
                    vec![json!(session)],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    Ok(rows.first().and_then(|row| {
        let document = DocumentId(row["document"].as_str()?.into());
        Some((document, row["untouched"].as_i64() == Some(1)))
    }))
}

impl super::NoteView {
    /// Retry on a failed run asks again the way that run was started, so notes that wrote
    /// themselves keep their guard.
    pub(super) fn retry_failed(&mut self, cx: &mut Context<Self>) {
        // Checked first: taking the error's target forgets the failed run.
        let session = self.session_id().filter(|_| !self.waits_offline(cx));
        let Some(session) = session.cloned() else {
            return;
        };
        let (target, trigger) = SummaryJobs::global(cx)
            .update(cx, |jobs, cx| jobs.take_error_target(&session, cx))
            .unwrap_or((None, SummaryTrigger::Manual));
        self.generate_summary_with_trigger(session, target, None, trigger, cx);
    }
}

impl SummaryJobs {
    /// An import asks for no notes itself: they start here. Stop and late passes claim theirs
    /// first, so nothing is left for this to do.
    pub(crate) fn follow_uploads(&mut self, runtime: RuntimeHandle, cx: &mut Context<Self>) {
        let uploads = crate::meeting::upload::Uploads::global(cx);
        cx.subscribe(&uploads, move |this, _, event, cx| {
            let UploadEvent::Transcribed(session) = event else {
                return;
            };
            this.claim_auto_summary(runtime.clone(), session.clone(), cx);
        })
        .detach();
    }

    /// Every Stop asks for notes, open note or not. A transcript still on its way skips here,
    /// and `transcript_landed` asks again when it is whole.
    pub(crate) fn recording_stopped(
        &mut self,
        runtime: RuntimeHandle,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        let uploads = crate::meeting::upload::Uploads::global(cx);
        uploads.update(cx, |uploads, cx| {
            uploads.capture_transcribed(session.clone(), cx)
        });
        self.claim_auto_summary(runtime, session, cx);
    }

    /// Words arrived from a later pass. A complete transcript gets notes, or rewrites the ones
    /// made from part of it; an incomplete one (no hours left) gets notes once. Notes the
    /// person has changed are never touched.
    pub(crate) fn transcript_landed(
        &mut self,
        runtime: RuntimeHandle,
        session: SessionId,
        complete: bool,
        cx: &mut Context<Self>,
    ) {
        let hosted_access = crate::product::account::has(crate::product::account::LANGUAGE, cx);
        cx.spawn(async move |this, cx| {
            let Ok(partial) = partial_notes(&runtime, session.clone()).await else {
                return;
            };
            let write = match &partial {
                Some(_) => complete,
                None if complete => false,
                None => matches!(
                    due(&runtime, session.clone(), true, false, hosted_access).await,
                    Ok(AutoSummary::Generate)
                ),
            };
            let _ = this.update(cx, |this, cx| {
                let (target, trigger) = match partial {
                    Some((document, true)) if write => {
                        (Some(document), SummaryTrigger::Auto { if_empty: false })
                    }
                    None if complete => {
                        let uploads = crate::meeting::upload::Uploads::global(cx);
                        uploads.update(cx, |uploads, cx| uploads.retried(&session, cx));
                        return this.claim_auto_summary(runtime, session, cx);
                    }
                    None if write => (None, SummaryTrigger::Partial),
                    _ => return,
                };
                this.generate(runtime, session.clone(), target, None, trigger, cx);
                cx.emit(SummaryEvent::AutoStarted(session));
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use futures::StreamExt;

    use super::*;
    use crate::meeting::ai::{AiServices, ProviderAdapter, ProviderEvent, Request};
    use crate::meeting::ai_view::AiViewServices;

    struct Counted(AtomicUsize);

    impl ProviderAdapter for Counted {
        fn stream(
            &self,
            _request: Request,
        ) -> futures::future::BoxFuture<
            'static,
            Result<futures::stream::BoxStream<'static, Result<ProviderEvent>>>,
        > {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                let notes = ProviderEvent::Text("# Decisions\n\n- Shipped".into());
                Ok(futures::stream::once(async { Ok(notes) }).boxed())
            })
        }
    }

    /// A transcript long enough to write notes from.
    fn spoken_words() -> String {
        let words: Vec<_> = "We agreed to ship the update after reviewing all details. "
            .repeat(8)
            .split_whitespace()
            .enumerate()
            .map(|(index, word)| {
                let start_ms = index as i64 * 100;
                json!({"id": format!("w-{index}"), "text": word, "start_ms": start_ms,
                       "end_ms": start_ms + 80, "channel": 0})
            })
            .collect();
        json!(words).to_string()
    }

    /// No window is ever opened here.
    #[gpui::test]
    fn notes_are_written_once_after_stop_with_no_window(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("stop_notes.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let sql = |query: &'static str, params: Vec<Value>| {
            let runtime = runtime.clone();
            futures::executor::block_on(
                runtime
                    .submit(move |services| async move {
                        services
                            .executor
                            .execute(query.into(), params)
                            .await
                            .map_err(failure)
                    })
                    .unwrap()
                    .receive(),
            )
            .unwrap()
        };
        let words = spoken_words();
        sql(
            "INSERT INTO app_settings(id,value_json) VALUES
             ('current_llm_provider','\"openai\"'), ('current_llm_model','\"gpt-5\"'),
             ('capture_lifecycle_pending:late','{}')",
            vec![],
        );
        sql(
            "INSERT INTO sessions(id,title) VALUES ('whole','Call'), ('late','Call'), ('startup','Call'), ('imported','Call')",
            vec![],
        );
        sql(
            "INSERT INTO transcripts(id,session_id,words_json) VALUES
             ('t-1','whole',?), ('t-2','late',?), ('t-3','startup',?), ('t-4','imported',?)",
            vec![json!(words), json!(words), json!(words), json!(words)],
        );

        let provider = Arc::new(Counted(AtomicUsize::new(0)));
        let adapter: Arc<dyn ProviderAdapter> = provider.clone();
        let ai = Arc::new(
            AiServices::new(
                runtime.clone(),
                Arc::new(move |_| {
                    let adapter = adapter.clone();
                    Box::pin(async move { Ok(adapter) })
                }),
                Arc::new(|_, _, _| Box::pin(async { Ok(Value::Null) })),
                Arc::new(|_| false),
            )
            .unwrap(),
        );
        let finished = Arc::new(Mutex::new(0));
        let count = finished.clone();
        let subtitled = Arc::new(Mutex::new(false));
        let seen = subtitled.clone();
        let (jobs, _events) = cx.update(|cx| {
            cx.set_global(AiViewServices {
                ai,
                context: crate::meeting::context::resolver(runtime.clone()),
                approvals: crate::meeting::tools::Approvals::default(),
            });
            crate::application::toasts::install(cx);
            let jobs = SummaryJobs::global(cx);
            let events = cx.subscribe(&jobs, move |_, event, _| {
                if let SummaryEvent::AutoFinished { session, .. } = event {
                    *count.lock().unwrap() += 1;
                    *seen.lock().unwrap() |= &*session.0 == "subtitled";
                }
            });
            jobs.update(cx, |jobs, cx| jobs.follow_uploads(runtime.clone(), cx));
            (jobs, events)
        });
        let settle = |cx: &mut gpui::TestAppContext, answers: usize| {
            for _ in 0..12_000 {
                cx.executor().advance_clock(Duration::from_millis(5));
                cx.run_until_parked();
                if *finished.lock().unwrap() >= answers {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no answer {answers}");
        };
        let stop = |cx: &mut gpui::TestAppContext, session: &str| {
            let session = SessionId(session.into());
            cx.update(|cx| {
                jobs.update(cx, |jobs, cx| {
                    jobs.recording_stopped(runtime.clone(), session, cx)
                })
            });
        };
        let land = |cx: &mut gpui::TestAppContext| {
            let session = SessionId("late".into());
            cx.update(|cx| {
                jobs.update(cx, |jobs, cx| {
                    jobs.transcript_landed(runtime.clone(), session, true, cx)
                })
            });
        };
        let calls = || provider.0.load(Ordering::SeqCst);

        stop(cx, "whole");
        settle(cx, 1);
        assert_eq!(calls(), 1, "whole at Stop");

        stop(cx, "late");
        settle(cx, 2);
        assert_eq!(calls(), 1, "not before the transcript is whole");
        sql(
            "DELETE FROM app_settings WHERE id = 'capture_lifecycle_pending:late'",
            vec![],
        );
        land(cx);
        settle(cx, 3);
        assert_eq!(calls(), 2, "written when it lands");

        land(cx);
        settle(cx, 4);
        stop(cx, "whole");
        settle(cx, 5);
        assert_eq!(calls(), 2, "never twice");

        cx.update(|cx| {
            let finished_at_startup = crate::meeting::recovery::InterruptedCapture {
                session: SessionId("startup".into()),
                transcript: "t-3".into(),
                title: "Call".into(),
                retained: true,
                result: Ok(()),
            };
            crate::application::retry::land_notes(runtime.clone(), &finished_at_startup, cx)
        });
        settle(cx, 6);
        assert_eq!(calls(), 3, "written for a note finished at the next launch");

        // All an import does when its words are in.
        cx.update(|cx| {
            crate::meeting::upload::Uploads::global(cx).update(cx, |uploads, cx| {
                uploads.capture_transcribed(SessionId("imported".into()), cx)
            })
        });
        settle(cx, 7);
        assert_eq!(calls(), 4, "written after an import");

        // A subtitle file brought into a note that already has notes leaves them alone.
        sql(
            "INSERT INTO sessions(id,title) VALUES ('subtitled','Call')",
            vec![],
        );
        let mine = json!({"type": "doc", "content": [{"type": "paragraph",
            "content": [{"type": "text", "text": "My own notes"}]}]})
        .to_string();
        sql(
            "INSERT INTO session_documents(id,session_id,kind,template_id,title,body_format,body) \
             VALUES ('mine','subtitled','summary','','Summary','prosemirror_json',?)",
            vec![json!(mine)],
        );
        let subtitles = directory.path().join("call.srt");
        // Each cue counts as one word: fewer than five is "too short" and writes nothing.
        let cues: String = (1..=8)
            .map(|cue| {
                format!(
                    "{cue}\n00:00:{cue:02},000 --> 00:00:{cue:02},900\n\
                     We agreed to ship the update after reviewing all details.\n\n"
                )
            })
            .collect();
        std::fs::write(&subtitles, cues).unwrap();
        cx.update(|cx| {
            crate::meeting::upload::Uploads::global(cx).update(cx, |uploads, cx| {
                uploads.import_transcript(&runtime, SessionId("subtitled".into()), subtitles, cx)
            })
        });
        // A count of answers can run ahead: wait for this note's own.
        for _ in 0..12_000 {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
            if *subtitled.lock().unwrap() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            *subtitled.lock().unwrap(),
            "no answer for the subtitle import"
        );
        assert_eq!(calls(), 4, "notes the person has are never rewritten");
        let kept = sql(
            "SELECT body FROM session_documents WHERE id = 'mine'",
            vec![],
        );
        assert_eq!(kept[0]["body"], json!(mine));

        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
