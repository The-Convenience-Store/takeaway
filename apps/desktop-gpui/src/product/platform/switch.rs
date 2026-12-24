//! What one account loaded never carries over to the next sign-in.

use std::sync::atomic::Ordering;

use super::*;

impl Platform {
    pub(super) fn session_number(&self) -> u64 {
        self.sessions.load(Ordering::SeqCst)
    }

    pub(super) async fn switched(&self, tokens: Tokens) {
        // A refresh still in flight for the old sign-in must not overwrite this one.
        let _refreshing = self.refreshing.lock().await;
        let _session = self.session_lock().await;
        self.sessions.fetch_add(1, Ordering::SeqCst);
        *self.google.lock().await = None;
        *self.outlook.lock().await = None;
        // No plan until the new account answers, so nothing is sent under the old one's name.
        // The name itself stays: blanking it would end a recording on a plain sign-in again.
        self.account.send_modify(|account| account.claims = None);
        self.keep(Some(tokens)).await;
    }

    pub(super) async fn forget(&self) {
        self.sessions.fetch_add(1, Ordering::SeqCst);
        *self.google.lock().await = None;
        *self.outlook.lock().await = None;
        self.keep(None).await;
        self.account.send_replace(Account::default());
    }

    /// The calendar token at `path`, cached in `slot`, or the platform's refusal. Not signed in
    /// counts as a 401.
    pub(super) async fn calendar_token(
        &self,
        slot: &Mutex<Option<(String, u64)>>,
        path: &str,
    ) -> Result<std::result::Result<String, StatusCode>> {
        if let Some((token, expires_at)) = slot.lock().await.as_ref()
            && *expires_at > now() + 60
        {
            return Ok(Ok(token.clone()));
        }
        let asked = self.session_number();
        // The slot stays unlocked from here: a refused refresh forgets the sign-in, which clears
        // this slot, and would wait forever on a lock held across it.
        let Ok(access) = self.access_token().await else {
            return Ok(Err(StatusCode::UNAUTHORIZED));
        };
        let url = self
            .config
            .issuer
            .join(path)
            .map_err(|_| failure("Invalid sign-in address"))?;
        let response = self
            .client
            .post(url)
            .bearer_auth(access)
            .send()
            .await
            .map_err(|_| failure("Takeaway couldn't reach its server. Check your connection."))?;
        if !response.status().is_success() {
            return Ok(Err(response.status()));
        }
        #[derive(serde::Deserialize)]
        struct Granted {
            access_token: String,
            expires_at: u64,
        }
        let granted: Granted = response
            .json()
            .await
            .map_err(|_| failure("Takeaway's server sent an answer it couldn't read."))?;
        // A sign-out or another sign-in that landed meanwhile must not leave this token cached.
        if self.tokens.lock().await.is_some() && asked == self.session_number() {
            *slot.lock().await = Some((granted.access_token.clone(), granted.expires_at));
        }
        Ok(Ok(granted.access_token))
    }
}

#[cfg(test)]
mod tests {
    use wiremock::MockServer;

    use super::super::tests::platform;
    use super::*;

    #[tokio::test]
    async fn a_new_sign_in_drops_the_earlier_accounts_plan_and_calendar_token() {
        let server = MockServer::start().await;
        let platform = platform(&server, Arc::default()).await;
        *platform.google.lock().await = Some(("a-calendar".into(), u64::MAX));
        platform.account.send_modify(|account| {
            account.claims = Some(Claims {
                plan: "light".into(),
                status: "active".into(),
                limits: Default::default(),
                remaining: Default::default(),
                period_end: None,
                team_id: None,
                tier: Default::default(),
                trial_available: Default::default(),
            })
        });
        let before = platform.session_number();
        platform
            .switched(Tokens {
                access_token: "b".into(),
                refresh_token: None,
                expires_at: u64::MAX,
            })
            .await;
        assert!(platform.google.lock().await.is_none());
        assert!(platform.account().claims.is_none());
        assert_ne!(platform.session_number(), before);
    }
}
