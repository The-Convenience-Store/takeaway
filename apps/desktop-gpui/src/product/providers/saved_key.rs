//! Whether the open card already has a key, so its empty box can say so.

use std::sync::Arc;

use gpui::Context;

use super::ProviderView;
use crate::meeting::config::ProviderKind;

/// Stands in for the keychain's "is a key saved?" in tests.
type Lookup = Arc<dyn Fn(ProviderKind, &str) -> bool + Send + Sync>;

pub(super) struct KeyLookup(pub Lookup);

impl gpui::Global for KeyLookup {}

impl ProviderView {
    pub(super) fn set_key_saved(&mut self, saved: bool, cx: &mut Context<Self>) {
        self.key_saved = saved;
        let hint = if saved {
            crate::i18n::t("Key saved. Enter a new one to replace it.", cx)
        } else {
            crate::i18n::t("Enter your API key", cx)
        };
        self.secret.update(cx, |input, cx| {
            input.set_placeholder(hint);
            cx.notify();
        });
    }

    /// Only whether the open card has a key. The key itself is never read.
    pub(super) fn check_saved_key(&mut self, cx: &mut Context<Self>) {
        let kind = self.kind;
        let Some(provider) = self.expanded else {
            return self.set_key_saved(false, cx);
        };
        let in_row = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.has_stored_api_key(kind, provider));
        self.set_key_saved(in_row, cx);
        if in_row {
            return;
        }
        let ask = cx.try_global::<KeyLookup>().map(|lookup| lookup.0.clone());
        let Ok(reply) = self.services.runtime.service(move |_| async move {
            tokio::task::spawn_blocking(move || match ask {
                Some(ask) => ask(kind, provider),
                None => crate::meeting::config::key_is_saved(kind, provider),
            })
            .await
            .map_err(super::failure)
        }) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let Ok(true) = reply.receive().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.kind == kind && this.expanded == Some(provider) {
                    this.set_key_saved(true, cx);
                }
            });
        })
        .detach();
    }
}
