//! Keeps a chat that used a locked or deleted note off the screen and out of new requests.

use std::sync::Arc;

use desktop_runtime::{CancellationToken, Result, RuntimeHandle};
use gpui::Context;

use super::{ChatView, store};

/// Whether the saved chat may be read: a hidden one has no messages to give.
async fn readable(runtime: &RuntimeHandle, group: &Arc<str>) -> Result<bool> {
    let saved = store::messages(runtime, group.clone(), CancellationToken::new())?;
    Ok(!saved.receive().await?.is_empty())
}

/// Earlier turns stay out of a request once a note they used can't be read.
pub(super) async fn extend<T>(
    messages: &mut Vec<T>,
    history: Vec<T>,
    new_chat: bool,
    runtime: &RuntimeHandle,
    group: &Arc<str>,
) -> Result<()> {
    if new_chat || readable(runtime, group).await? {
        messages.extend(history);
    }
    Ok(())
}

impl ChatView {
    /// A note locked, unlocked or left: clears the chat on screen if it can no longer be read.
    pub(super) fn recheck_access(&mut self, cx: &mut Context<Self>) {
        // The open list may still name a chat that just became hidden.
        if std::mem::take(&mut self.history_open) {
            cx.notify();
        }
        let Some(group) = self.group.clone() else {
            return;
        };
        if self.entries.is_empty() {
            return;
        }
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            if readable(&runtime, &group).await.unwrap_or(true) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.group.as_ref() == Some(&group) {
                    this.new_chat(cx);
                }
            });
        })
        .detach();
    }
}
