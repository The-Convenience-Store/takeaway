//! After an update, the next
//! launch opens "What's new". The first launch only records the version.

use desktop_runtime::{Result, RuntimeHandle, ServiceError};
use gpui::Context;
use serde_json::{Value, json};

use super::ApplicationView;
use crate::workspace::{changelog, navigation::Route};

const LAST_SEEN_KEY: &str = "gpui_last_seen_version";

/// Whether to show the release notes: a different version was seen before.
pub fn updated(last_seen: Option<&str>, current: &str) -> bool {
    last_seen.is_some_and(|last| !last.is_empty() && last != current)
}

/// Records `current` as seen and returns the previously seen version.
async fn record(runtime: &RuntimeHandle, current: &str) -> Result<Option<String>> {
    let previous =
        crate::product::local::data::setting_value(runtime, LAST_SEEN_KEY.into()).await?;
    let stored = json!(current).to_string();
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO app_settings (id, value_json, updated_at) VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at".into(),
                    vec![json!(LAST_SEEN_KEY), json!(stored)],
                )
                .await
                .map(|_| ())
                .map_err(|error| ServiceError::Failed(error.to_string().into()))
        })?
        .receive()
        .await?;
    Ok(previous.as_ref().and_then(Value::as_str).map(str::to_owned))
}

pub(super) fn open_changelog_route(this: &mut ApplicationView, cx: &mut Context<ApplicationView>) {
    let pending = this.pending_product.take();
    this.workspace.update(cx, |workspace, cx| {
        workspace.open_route(Route::Changelog, true, cx)
    });
    if let Some(mut pending) = pending {
        pending.workspace_route = this.workspace.read(cx).current_route();
        this.pending_product = Some(pending);
    }
}

/// Call once the runtime is ready.
pub(super) fn open_after_update(runtime: RuntimeHandle, cx: &mut Context<ApplicationView>) {
    let current = changelog::current_version();
    if current.is_empty() {
        return;
    }
    cx.spawn(async move |this, cx| {
        let previous = match record(&runtime, current).await {
            Ok(previous) => previous,
            Err(error) => {
                tracing::warn!(%error, "last seen version was not recorded");
                return;
            }
        };
        // One quiet note, not a tab that opens by itself; Help › What's new keeps them.
        if updated(previous.as_deref(), current) {
            let _ = this.update(cx, |_, cx| {
                let title = crate::i18n::tf("Takeaway is updated to {0}", &[("0", current)], cx);
                let action = crate::i18n::t_resolved("What's new", cx);
                let this = cx.entity().downgrade();
                crate::application::toasts::show(
                    crate::application::toasts::Toast::success(title).localized_action(
                        action,
                        move |_, cx| {
                            let _ = this.update(cx, open_changelog_route);
                        },
                    ),
                    cx,
                );
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first launch after an update shows what's new and records this version as seen.
    #[tokio::test]
    async fn the_last_seen_version_is_recorded_and_returned_at_the_next_launch() {
        let root = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: root.path().join("library.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        assert_eq!(record(&runtime, "0.1.0").await.unwrap(), None);

        let previous = record(&runtime, "0.1.1").await.unwrap();

        assert_eq!(previous.as_deref(), Some("0.1.0"));
        assert!(updated(previous.as_deref(), "0.1.1"));
        assert_eq!(
            record(&runtime, "0.1.1").await.unwrap().as_deref(),
            Some("0.1.1")
        );
        runtime.shutdown().await.unwrap();
    }

    #[test]
    fn release_notes_open_only_after_the_version_changes() {
        assert!(!updated(None, "0.1.1"));
        assert!(!updated(Some(""), "0.1.1"));
        assert!(!updated(Some("0.1.1"), "0.1.1"));
        assert!(updated(Some("0.1.0"), "0.1.1"));
    }
}
