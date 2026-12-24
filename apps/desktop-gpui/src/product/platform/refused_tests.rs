use super::tests::{MemoryStore, platform};
use super::*;

/// The new tokens arrive before the person has loaded, and a recording must live through the gap.
#[tokio::test]
async fn signing_in_again_stays_refused_until_the_person_has_loaded() {
    let server = wiremock::MockServer::start().await;
    let platform = platform(&server, Arc::new(MemoryStore::default())).await;
    platform
        .refused
        .store(true, std::sync::atomic::Ordering::Release);
    platform
        .keep(Some(Tokens {
            access_token: "new".into(),
            refresh_token: Some("new-refresh".into()),
            expires_at: u64::MAX,
        }))
        .await;
    assert!(platform.session_refused());
}
