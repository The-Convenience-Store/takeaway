use super::*;

#[test]
fn parses_model_id() {
    assert_eq!(
        MODEL_ID.parse::<AppleSpeechModel>().unwrap(),
        AppleSpeechModel::Default
    );
    assert!("soniqo-parakeet-batch".parse::<AppleSpeechModel>().is_err());
}

#[test]
fn local_model_requires_matching_base_url() {
    assert!(local_model_from_request(LOCAL_BASE_URL, MODEL_ID).is_some());
    assert!(local_model_from_request("soniqo://local", MODEL_ID).is_none());
    assert!(local_model_from_request(LOCAL_BASE_URL, "whisper-tiny").is_none());
}

#[test]
fn locale_matching_widens_only_for_bare_language_tags() {
    assert!(locale_matches("en-US", "en"));
    assert!(locale_matches("en-US", "en-US"));
    assert!(locale_matches("en-US", "EN-us"));
    assert!(!locale_matches("en-US", "en-GB"));
    assert!(!locale_matches("ko-KR", "en"));
}

#[test]
fn session_locale_requires_a_system_settings_language() {
    // Off macOS there are no preferred locales, so nothing resolves.
    if !cfg!(target_os = "macos") {
        let korean: takeaway_language::Language = "ko".parse().unwrap();
        assert_eq!(resolve_session_locale(&[korean]), None);
        return;
    }

    let Ok(preferred) = preferred_locales() else {
        return;
    };

    // A language the user has not added never resolves, whatever Apple supports.
    let unsupported: takeaway_language::Language = "hi".parse().unwrap();
    assert_eq!(resolve_session_locale(&[unsupported]), None);

    if let Some(first) = preferred.first() {
        let base = first.split('-').next().unwrap();
        let language: takeaway_language::Language = base.parse().unwrap();
        assert_eq!(
            resolve_session_locale(&[language]).as_deref(),
            Some(first.as_str())
        );

        // No requested language falls back to the primary System Settings language.
        assert_eq!(resolve_session_locale(&[]).as_deref(), Some(first.as_str()));
        assert_eq!(settings_locale().unwrap(), *first);
    }
}

#[test]
fn settings_locale_requires_macos_system_languages() {
    if !cfg!(target_os = "macos") {
        assert!(matches!(settings_locale(), Err(Error::UnsupportedPlatform)));
    }
}

#[test]
fn batch_response_reports_native_timing_source() {
    let response = batch_response_from_transcripts(vec![FileTranscript {
        text: "hello  world".to_string(),
        duration_seconds: 2.0,
        words: vec![Word {
            text: "hello".to_string(),
            start: 0.0,
            end: 0.5,
            confidence: Some(0.8),
        }],
    }]);

    assert_eq!(
        response.results.channels[0].alternatives[0].transcript,
        "hello world"
    );
    assert_eq!(response.metadata["timing_source"], "native");
    assert_eq!(response.metadata["duration"], 2.0);
    assert_eq!(response.results.channels[0].alternatives[0].words.len(), 1);
}
