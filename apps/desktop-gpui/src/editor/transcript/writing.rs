//! The transcript while it is being written.

use std::time::Duration;

use desktop_runtime::SessionId;
use gpui::{App, Context, Task, div, prelude::*};

use super::TranscriptView;
use crate::{
    application::retry::Waiting,
    meeting::{
        MeetingServices, live::SessionMode, retention::session_directory, upload::Phase,
        written::Written,
    },
    ui::{theme::Theme, writing},
};

/// How often the pieces still waiting are counted.
const COUNT_EVERY: Duration = Duration::from_secs(2);

impl TranscriptView {
    pub(super) fn watch_written(session: &SessionId, cx: &mut Context<Self>) -> Task<()> {
        cx.observe_global::<Waiting>(|_, cx| cx.notify()).detach();
        let session = session.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let folder = cx.update(|cx| {
                    let vault = &cx.try_global::<MeetingServices>()?.vault;
                    session_directory(vault, &session).ok()
                });
                if let Some(folder) = folder {
                    let now = cx
                        .background_executor()
                        .spawn(async move { Written::read(&folder) })
                        .await;
                    let updated = this.update(cx, |this, cx| {
                        let now = now.map(|now| now.after(this.written));
                        if this.written != now {
                            this.written = now;
                            cx.notify();
                        }
                    });
                    if updated.is_err() {
                        return;
                    }
                }
                cx.background_executor().timer(COUNT_EVERY).await;
            }
        })
    }

    /// Pieces wait, the meeting is over and nothing holds them back.
    pub(super) fn coming(&self, cx: &App) -> bool {
        let recording = self
            .live(cx)
            .is_some_and(|live| live.mode == SessionMode::Active);
        self.written.is_some() && !recording && !Waiting::blocked(&self.session, cx)
    }

    pub(super) fn being_written(&self, id: &'static str, colors: Theme, cx: &App) -> gpui::Div {
        let count = self.written.and_then(Written::minutes);
        being_written(id, label(cx), colors, count, cx)
    }
}

fn label(cx: &App) -> &'static str {
    crate::i18n::t("Writing your transcript", cx)
}

/// The shared "being written" state, placed as the transcript's own lines are.
fn being_written(
    id: &'static str,
    label: &'static str,
    colors: Theme,
    count: Option<(u64, u64)>,
    cx: &App,
) -> gpui::Div {
    let count = count.map(|(done, total)| {
        let done_text = done.to_string();
        let text = crate::i18n::tf(
            "{0} of {1} minutes written",
            &[("0", &done_text), ("1", &total.to_string())],
            cx,
        );
        (text, done as f32 / total as f32)
    });
    div()
        .w_full()
        .px_2()
        .pt_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(writing::writing(
            id,
            label,
            writing::Shape::Transcript,
            colors,
            count,
        ))
}

/// An upload being written: the same state, its percentage and Stop transcription.
pub(super) fn batching(
    colors: Theme,
    phase: Phase,
    percentage: f64,
    stop: Option<gpui::Stateful<gpui::Div>>,
    cx: &App,
) -> gpui::Div {
    let label = match phase {
        Phase::Importing => crate::i18n::t("Importing audio...", cx),
        Phase::Transcribing => label(cx),
    };
    let done = (percentage > 0.).then(|| {
        let percent = format!("{}", (percentage * 100.).round());
        div()
            .text_sm()
            .text_color(colors.muted_foreground)
            .child(crate::i18n::tf("{0}% complete", &[("0", &percent)], cx))
    });
    being_written("transcript-batching", label, colors, None, cx)
        .children(done)
        .children(stop.map(|stop| div().flex().child(stop)))
}
