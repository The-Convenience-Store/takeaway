use super::*;

/// A note that gave up on a refused key tries the new one.
#[gpui::test]
fn saving_a_key_tries_waiting_notes_again(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let mut kicks = cx.update(crate::application::retry::kick_channel_for_test);
    fixture.view.update(cx, |view, cx| {
        view.expanded = Some("deepgram");
        view.secret
            .update(cx, |input, cx| input.set_text("new-key".into(), cx));
        view.save_provider(cx);
    });
    fixture.settle(cx);
    assert!(kicks.try_recv().is_ok());
    fixture.shutdown();
}

#[gpui::test]
fn rejected_model_choice_keeps_unsaved_provider_card_drafts(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.set_on_device(
        crate::meeting::config::OnDeviceStatus {
            soniqo_available: true,
            apple_speech_available: true,
            installed_stt_models: Default::default(),
            apple_foundation_unavailable: Some(
                "Enable Apple Intelligence in System Settings.".into(),
            ),
        },
        cx,
    );
    let view = fixture.view.clone();
    view.update(cx, |view, cx| {
        view.select_kind(ProviderKind::Llm, cx);
        view.expanded = Some("openai");
        view.secret.update(cx, |input, cx| {
            input.set_text("unsaved-openai-key".into(), cx);
            cx.emit(InputEvent::Changed);
        });
        view.dirty_card = true;
        view.draft = Some("apple_foundation");
        view.model.update(cx, |input, cx| {
            input.set_text(provider_catalog::APPLE_FOUNDATION_MODEL.into(), cx);
        });
        view.save_choice(cx);
    });
    fixture.settle(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.secret.read(cx).buffer.text, "unsaved-openai-key");
        assert!(view.has_unsaved(cx));
        assert!(
            view.status.contains("Enable Apple Intelligence"),
            "{}",
            view.status
        );
    });
    fixture.shutdown();
}
