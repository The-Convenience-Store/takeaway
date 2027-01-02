//! What counts as an unsaved edit on a provider's card.

use gpui::Context;

use super::{ProviderView, catalog};

impl ProviderView {
    /// A box changed. Typing back what was there, or clearing it, is no edit, so the page can
    /// be left. A save in flight keeps it dirty.
    pub(super) fn note_edit(&mut self, model: bool, cx: &mut Context<Self>) {
        if model {
            let text = &self.model.read(cx).buffer.text;
            self.dirty_choice =
                self.operation.is_some() || (!text.is_empty() && *text != self.current("model"));
            self.manual_model = true;
        } else {
            self.dirty_card = self.operation.is_some() || self.has_unsaved_card_edits(cx);
        }
    }

    pub(super) fn has_unsaved_card_edits(&self, cx: &gpui::App) -> bool {
        let typed = &self.base.read(cx).buffer.text;
        // An empty box stands for the provider's own address, so clearing a saved custom one
        // is a change.
        self.expanded.is_some_and(|id| {
            let address = if typed.is_empty() {
                self.catalog_base(id)
            } else {
                typed.clone()
            };
            address != self.stored_base(id)
        }) || !self.secret.read(cx).buffer.text.is_empty()
            || [&self.base, &self.secret]
                .into_iter()
                .any(|input| input.read(cx).buffer.marked.is_some())
    }

    /// The provider's own address, from the catalog.
    pub(super) fn catalog_base(&self, provider: &str) -> String {
        catalog(self.kind)
            .iter()
            .find(|info| info.id == provider)
            .map(|info| info.base_url.to_owned())
            .unwrap_or_default()
    }
}
