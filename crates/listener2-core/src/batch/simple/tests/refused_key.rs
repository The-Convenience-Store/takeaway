use super::*;

#[tokio::test]
async fn another_services_refused_key_is_its_own_kind() {
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let app = Router::new().fallback(move || async move { status });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let audio = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        write_test_wav(audio.path());
        let error = run_direct_batch_with_timeout::<speech_client::DeepgramAdapter>(
            "deepgram",
            hosted_params(format!("http://{address}/v1"), audio.path()),
            speech_interface::ListenParams::default(),
            Duration::from_secs(5),
        )
        .await
        .expect_err("the key was refused");
        assert_eq!(
            error.transcription_kind(),
            speech_client::TranscriptionErrorKind::KeyRefused,
            "{status}"
        );
        server.abort();
    }
}

#[tokio::test]
async fn takeaways_own_403_still_means_signed_out() {
    let app = Router::new().fallback(|| async { StatusCode::FORBIDDEN });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let audio = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    write_test_wav(audio.path());
    let error = run_direct_batch_with_timeout::<speech_client::TakeawayAdapter>(
        "takeaway",
        hosted_params(format!("http://{address}/stt"), audio.path()),
        speech_interface::ListenParams::default(),
        Duration::from_secs(5),
    )
    .await
    .expect_err("the session was refused");
    assert_eq!(
        error.transcription_kind(),
        speech_client::TranscriptionErrorKind::SignedOut
    );
    server.abort();
}
