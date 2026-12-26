//! The app's end of hosted transcription. The whole path, top to bottom, is in
//! `listener2-core/src/batch/simple/hosted.rs`; this module turns what comes back into the app's
//! own typed error, which recovery and `application::retry` decide by, never by its words.

use desktop_runtime::ServiceError;

/// Where a hosted run gets a fresh access token: the selected provider's connection, asked again.
/// Tokens live minutes; a long run's segments and checks ask this rather than reuse the first.
/// Bound to the account that started the run: after a switch its audio gets no token.
pub(crate) async fn fresh_tokens(
    services: super::config::ProviderServices,
) -> takeaway_listener2_core::TokenSource {
    let started = account(&services).await;
    std::sync::Arc::new(move |refused: Option<String>| {
        let (services, started) = (services.clone(), started.clone());
        refuse(refused);
        Box::pin(async move {
            let request = match super::config::preferences(&services.runtime).await {
                Ok(preferences) => crate::dictation::transcribe::Request { preferences },
                Err(_) => return speech_client::Renewal::Unavailable,
            };
            let token = crate::dictation::transcribe::target(&services, &request)
                .await
                // Never a key the person chose for another provider: that one goes only there.
                .map(|target| takeaway_token(&target.provider, target.api_key));
            if account(&services).await != started {
                return speech_client::Renewal::Unavailable;
            }
            renewal(token)
        })
    })
}

/// Who is signed in, when the account can be read.
async fn account(services: &super::config::ProviderServices) -> Option<String> {
    (services.cloud)().await.ok().map(|access| access.user_id)
}

/// What a token source answers. Signed out only on the account's typed answer (it refused the
/// session, or there is none); anything else, whatever its words (offline, a server fault, a held
/// lock, a refusal the account can't confirm, a switch of provider), is no token for now.
pub(crate) fn renewal(token: desktop_runtime::Result<Option<String>>) -> speech_client::Renewal {
    use speech_client::Renewal;
    match token {
        Ok(Some(token)) => Renewal::Token(token),
        Ok(None) => Renewal::Unavailable,
        Err(ServiceError::SignedOut(_)) => Renewal::SignedOut,
        Err(_) => Renewal::Unavailable,
    }
}

/// The access token the hosted server just refused. The app's cloud resolver takes it on its next
/// ask and has the account renew the session for it, instead of handing back a cached token that
/// is still in date (a key-list stall or clock skew on the server).
// shortcut: one cell for the process, since the token sources reach the account only through the
// cloud resolver; carry it through CloudResolver if more than one account is ever signed in.
static REFUSED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) fn refuse(token: Option<String>) {
    if let Some(token) = token
        && let Ok(mut refused) = REFUSED.lock()
    {
        *refused = Some(token);
    }
}

/// The token to renew past, once.
pub(crate) fn take_refused() -> Option<String> {
    REFUSED.lock().ok().and_then(|mut refused| refused.take())
}

/// A transcription failure, typed by the hosted contract's kind, so what happens next never
/// depends on the words a person reads.
pub(crate) fn transcription_failure(error: takeaway_listener2_core::Error) -> ServiceError {
    use desktop_runtime::TranscriptionErrorKind as Kind;
    use speech_client::TranscriptionErrorKind as Wire;
    let kind = match error.transcription_kind() {
        Wire::SignedOut => Kind::SignedOut,
        Wire::KeyRefused => Kind::KeyRefused,
        Wire::OutOfHours => Kind::OutOfHours,
        Wire::Paused => Kind::Paused,
        Wire::Offline => Kind::Offline,
        Wire::RejectedFormat => Kind::RejectedFormat,
        Wire::TooLong => Kind::TooLong,
        Wire::ProviderDown => Kind::ProviderDown,
        Wire::RateLimited => Kind::RateLimited,
        Wire::NoRoute => Kind::NoRoute,
        Wire::BadRequest => Kind::BadRequest,
        Wire::RerunLimit => Kind::RerunLimit,
        Wire::Other => Kind::Other,
    };
    ServiceError::Transcription {
        kind,
        message: error.to_string().into(),
    }
}

/// The token a hosted segment may ask again for: only Takeaway's own. If the person switched to
/// their own provider mid-run, its key must never go to Takeaway's servers; the run keeps the
/// token it started with instead.
pub(crate) fn takeaway_token(
    provider: &takeaway_listener2_core::BatchProvider,
    api_key: String,
) -> Option<String> {
    matches!(provider, takeaway_listener2_core::BatchProvider::Takeaway).then_some(api_key)
}

#[cfg(test)]
mod tests {
    use desktop_runtime::TranscriptionErrorKind as Kind;

    use super::*;

    #[test]
    fn only_a_takeaway_token_is_handed_to_a_hosted_run() {
        use takeaway_listener2_core::BatchProvider;
        assert_eq!(
            takeaway_token(&BatchProvider::Takeaway, "tk".into()).as_deref(),
            Some("tk")
        );
        // Switched to their own key mid-run: that key never reaches Takeaway.
        assert_eq!(
            takeaway_token(&BatchProvider::Deepgram, "dg-secret".into()),
            None
        );
    }

    #[test]
    fn only_a_refused_session_is_a_sign_out_to_the_hosted_run() {
        use desktop_runtime::ServiceError;
        use speech_client::Renewal;
        let failed = |words: &str| Err(ServiceError::Failed(words.into()));
        assert_eq!(renewal(Ok(Some("t".into()))), Renewal::Token("t".into()));
        // The account refused the session, or there is none.
        assert_eq!(
            renewal(Err(ServiceError::SignedOut(
                "Sign in again to continue.".into()
            ))),
            Renewal::SignedOut
        );
        // Words alone never sign anyone out (review 12-20).
        for transient in [
            "Sign in again to continue.",
            "Sign in to continue",
            "Takeaway couldn't reach sign-in. Check your connection.",
            crate::product::account::UNAVAILABLE,
            "Sign-in answered 503.",
        ] {
            assert_eq!(
                renewal(failed(transient)),
                Renewal::Unavailable,
                "{transient}"
            );
        }
        assert_eq!(renewal(Ok(None)), Renewal::Unavailable);
    }

    #[test]
    fn a_refused_piece_keeps_its_kind_and_its_words() {
        let refused =
            takeaway_listener2_core::Error::from(takeaway_listener2_core::BatchFailure::Rejected {
                provider: "takeaway".into(),
                message: "No hours left.".into(),
                kind: speech_client::TranscriptionErrorKind::OutOfHours,
            });
        let error = transcription_failure(refused);
        assert_eq!(error.transcription_kind(), Some(Kind::OutOfHours));
        assert_eq!(error.to_string(), "No hours left.");
    }

    #[test]
    fn a_provider_outage_reaches_the_app_as_busy_never_a_failed_try() {
        for wire in [
            speech_client::TranscriptionErrorKind::ProviderDown,
            speech_client::TranscriptionErrorKind::RateLimited,
        ] {
            let down = takeaway_listener2_core::Error::from(
                takeaway_listener2_core::BatchFailure::Rejected {
                    provider: "takeaway".into(),
                    message: "busy, try again shortly".into(),
                    kind: wire,
                },
            );
            let kind = transcription_failure(down).transcription_kind();
            // The two kinds application::retry waits out by time (BUSY_FOR), not by tries.
            assert!(
                matches!(kind, Some(Kind::ProviderDown | Kind::RateLimited)),
                "{wire:?} became {kind:?}"
            );
        }
    }
}

#[cfg(test)]
mod account_tests {
    use super::super::config::{CloudAccess, ProviderServices};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn a_run_gets_no_token_once_another_account_is_signed_in() {
        futures::executor::block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (runtime, ready) =
                desktop_runtime::RuntimeHandle::start(desktop_runtime::Profile {
                    database: dir.path().join("switch.sqlite"),
                })
                .unwrap();
            ready.receive().await.unwrap();
            let switched = Arc::new(AtomicBool::new(false));
            let now = switched.clone();
            let services = ProviderServices {
                runtime: runtime.clone(),
                api_url: "http://127.0.0.1:9".into(),
                cloud: Arc::new(move || {
                    let user = if now.load(Ordering::SeqCst) { "b" } else { "a" };
                    Box::pin(async move {
                        Ok(CloudAccess {
                            access_token: format!("token-{user}"),
                            user_id: user.into(),
                            speech: true,
                            language: true,
                        })
                    })
                }),
                local: Arc::new(|_| Box::pin(async { Ok(String::new()) })),
                on_device: Arc::new(|| Box::pin(async { Default::default() })),
                secret: Arc::new(|_, _| Box::pin(async { Ok(None) })),
                secret_write: Arc::new(|_, _, _| Box::pin(async { Ok(()) })),
            };
            let source = super::fresh_tokens(services).await;
            assert!(matches!(
                source(None).await,
                speech_client::Renewal::Token(_)
            ));
            switched.store(true, Ordering::SeqCst);
            assert!(matches!(
                source(None).await,
                speech_client::Renewal::Unavailable
            ));
            runtime.shutdown().await.unwrap();
        });
    }
}
