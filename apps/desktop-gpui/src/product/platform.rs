//! Sign-in and plan through the Convenience Store platform.
//!
//! Sign-in is OAuth 2.1 authorization code with PKCE in the person's browser. The code comes
//! back to a loopback listener on this computer, and the platform shows one Allow click every
//! time, because another app could catch a loopback redirect. Tokens live in the secure store.
//! The plan and what's left come from Takeaway's API (`/me`, `/allowance`), which checks the
//! token itself.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use desktop_runtime::{Result, ServiceError};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use takeaway_desktop_identity::Channel;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{Mutex, watch},
};
use zeroize::Zeroizing;

use super::{
    account::{Account, Claims, LANGUAGE, NO_PLAN, TRANSCRIPTION, User},
    secure_store::SecureStore,
};
use crate::meeting::config::CloudAccess;

/// The token audience of Takeaway's API, unless `TAKEAWAY_AUDIENCE` names another.
const AUDIENCE: &str = "https://takeaway.theconveniencestore.ai";
const SCOPE: &str = "takeaway:read takeaway:write takeaway:record google.calendar:read microsoft.calendar:read offline_access";
// `scope:key`, the form the channel secure store takes.
const TOKENS_KEY: &str = "platform:session";
/// How long the browser has to come back.
const SIGN_IN_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Refresh this long before the access token runs out.
const REFRESH_EARLY_SECONDS: u64 = 60;
const SIGNED_IN_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Takeaway</title>\
<body style=\"font:16px system-ui;margin:20vh auto;max-width:28em;text-align:center\">\
<h1 style=\"font-weight:400\">You're signed in.</h1><p>Go back to Takeaway. You can close this tab.</p>";
const FAILED_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Takeaway</title>\
<body style=\"font:16px system-ui;margin:20vh auto;max-width:28em;text-align:center\">\
<h1 style=\"font-weight:400\">Sign-in wasn't finished.</h1><p>Go back to Takeaway and try again.</p>";

fn failure(message: &'static str) -> ServiceError {
    ServiceError::Failed(message.into())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Where the platform is. Both addresses come from the environment at run time, or at build
/// time for a packaged app. Without them the app has no hosted sign-in.
#[derive(Clone, Debug)]
pub struct Config {
    pub issuer: Url,
    pub api: Url,
    /// What tokens are asked for. It must match the API's `AUDIENCE`.
    pub audience: String,
    pub client_id: &'static str,
}

impl Config {
    pub fn from_env(channel: Option<Channel>) -> Option<Self> {
        let read = |name: &str, built: Option<&'static str>| {
            std::env::var(name)
                .ok()
                .or_else(|| built.map(str::to_owned))
                .filter(|value| !value.trim().is_empty())
        };
        let issuer = read("TAKEAWAY_ISSUER_URL", option_env!("TAKEAWAY_ISSUER_URL"))?;
        let api = read("TAKEAWAY_API_URL", option_env!("TAKEAWAY_API_URL"))?;
        let mut config = Self::new(&issuer, &api, channel)?;
        if let Some(audience) = read("TAKEAWAY_AUDIENCE", option_env!("TAKEAWAY_AUDIENCE")) {
            config.audience = audience.trim().to_owned();
        }
        Some(config)
    }

    fn new(issuer: &str, api: &str, channel: Option<Channel>) -> Option<Self> {
        let parse = |value: &str| {
            let url: Url = value.trim().parse().ok()?;
            let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
            (url.scheme() == "https" || (url.scheme() == "http" && local)).then_some(url)
        };
        Some(Self {
            issuer: parse(issuer)?,
            api: parse(api)?,
            audience: AUDIENCE.to_owned(),
            client_id: match channel {
                Some(Channel::Stable) => "takeaway-desktop",
                Some(Channel::Staging) => "takeaway-desktop-staging",
                Some(Channel::Nightly) => "takeaway-desktop-nightly",
                Some(Channel::Dev) | None => "takeaway-desktop-dev",
            },
        })
    }

    fn issuer_path(&self, path: &str) -> Result<Url> {
        self.issuer
            .join(path)
            .map_err(|_| failure("Invalid sign-in address"))
    }

    fn api_path(&self, path: &str) -> Result<Url> {
        let base = self.api.as_str().trim_end_matches('/');
        format!("{base}{path}")
            .parse()
            .map_err(|_| failure("Invalid API address"))
    }

    /// The base the hosted speech provider connects to. Its adapter adds `/listen`.
    pub fn stt_base(&self) -> String {
        format!("{}/stt", self.api.as_str().trim_end_matches('/'))
    }
}

/// Whether this build signs in through the platform.
pub fn configured() -> bool {
    Config::from_env(None).is_some()
}

#[derive(Clone, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: u64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct Me {
    id: String,
    email: Option<String>,
}

/// The plan and what is left of it, as Takeaway's API reports it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Allowance {
    pub plan: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub period: Period,
    #[serde(default)]
    pub limits: std::collections::BTreeMap<String, f64>,
    #[serde(default)]
    pub remaining: std::collections::BTreeMap<String, f64>,
    /// Absent on older deployments, so unknown.
    #[serde(default, rename = "trialAvailable")]
    pub trial_available: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Period {
    #[serde(default)]
    pub end: String,
}

/// The PKCE pair: a random verifier and its SHA-256 challenge, both base64url.
fn pkce() -> (String, String) {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// What the browser brought back to the loopback listener.
#[derive(Debug, PartialEq, Eq)]
enum Callback {
    Code(String),
    Refused,
    /// Not our redirect: another path, or a state we didn't send.
    Ignored,
}

/// Reads the first line of the browser's request, `GET /callback?code=…&state=… HTTP/1.1`.
fn parse_callback(request_line: &str, expected_state: &str) -> Callback {
    let mut parts = request_line.split_whitespace();
    let (Some("GET"), Some(target)) = (parts.next(), parts.next()) else {
        return Callback::Ignored;
    };
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Callback::Ignored;
    };
    if url.path() != "/callback" {
        return Callback::Ignored;
    }
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    if param("state").as_deref() != Some(expected_state) {
        return Callback::Ignored;
    }
    match param("code") {
        Some(code) if !code.is_empty() && code.len() <= 2048 => Callback::Code(code),
        _ => Callback::Refused,
    }
}

/// The account as the rest of the app reads it.
fn account_from(me: &Me, allowance: &Allowance) -> Account {
    Account {
        user: Some(User {
            id: me.id.as_str().into(),
            email: me.email.as_deref().map(Into::into),
            created_at: None,
        }),
        claims: Some(Claims {
            plan: allowance.plan.clone(),
            status: allowance.status.clone(),
            limits: allowance.limits.clone(),
            remaining: allowance.remaining.clone(),
            period_end: chrono::DateTime::parse_from_rfc3339(&allowance.period.end)
                .ok()
                .map(|end| end.timestamp()),
            trial_available: allowance.trial_available,
        }),
    }
}

pub struct Platform {
    pub config: Config,
    store: Arc<dyn SecureStore>,
    client: reqwest::Client,
    tokens: Mutex<Option<Tokens>>,
    /// One refresh at a time: the platform may rotate the refresh token on use, so a second
    /// concurrent refresh would spend a dead token and sign the person out.
    refreshing: Mutex<()>,
    /// One sign-in at a time.
    signing_in: Mutex<()>,
    account: watch::Sender<Account>,
    /// Google's short-lived calendar token and when it runs out, in Unix seconds.
    google: Mutex<Option<(String, u64)>>,
    /// The same for Microsoft Graph.
    outlook: Mutex<Option<(String, u64)>>,
}

/// Whether Takeaway can read the person's Google Calendar right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleCalendar {
    /// A Google access token that only reads calendars.
    Token(String),
    /// Signed in, but no Google Calendar is connected.
    NotConnected,
    /// Not signed in, or signed in before Takeaway asked for calendar access.
    SignIn,
}

/// Whether Takeaway can read the person's Outlook calendar right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutlookCalendar {
    /// A Microsoft Graph access token that only reads calendars.
    Token(String),
    /// Signed in, but no Outlook calendar is connected.
    NotConnected,
    /// Not signed in, or signed in before Takeaway asked for calendar access.
    SignIn,
    /// Outlook calendars aren't offered here.
    Unavailable,
}

impl Platform {
    /// Loads a saved sign-in, if there is one. The account fills in after `refresh_account`.
    pub async fn new(config: Config, store: Arc<dyn SecureStore>) -> Arc<Self> {
        let tokens = match store.read(TOKENS_KEY.into()).await {
            Ok(Some(saved)) => serde_json::from_str(&saved).ok(),
            _ => None,
        };
        Arc::new(Self {
            config,
            store,
            // A stalled connection fails in time instead of leaving sign-in spinning.
            client: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            tokens: Mutex::new(tokens),
            refreshing: Mutex::new(()),
            signing_in: Mutex::new(()),
            account: watch::channel(Account::default()).0,
            google: Mutex::new(None),
            outlook: Mutex::new(None),
        })
    }

    pub fn accounts(&self) -> watch::Receiver<Account> {
        self.account.subscribe()
    }

    pub fn account(&self) -> Account {
        self.account.borrow().clone()
    }

    pub fn account_id(&self) -> Option<Arc<str>> {
        self.account.borrow().user.as_ref().map(|u| u.id.clone())
    }

    /// Opens the browser at the platform's sign-in and waits for it to come back. `provider`
    /// ("google", "github") goes straight to that provider; the platform falls back to its
    /// own page when the provider is off.
    pub async fn sign_in<F>(
        &self,
        provider: Option<&str>,
        open: impl FnOnce(Url) -> F,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<()>>,
    {
        let Ok(_one) = self.signing_in.try_lock() else {
            return Err(failure("Sign-in is already open in your browser."));
        };
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| failure("Takeaway couldn't start sign-in on this computer."))?;
        let port = listener
            .local_addr()
            .map_err(|_| failure("Takeaway couldn't start sign-in on this computer."))?
            .port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let (verifier, challenge) = pkce();
        let state = uuid::Uuid::new_v4().to_string();
        let mut url = self.config.issuer_path("/authorize")?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", self.config.client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", SCOPE)
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", &self.config.audience);
        if let Some(provider) = provider {
            url.query_pairs_mut().append_pair("provider", provider);
        }
        open(url).await?;

        let code = tokio::time::timeout(SIGN_IN_WINDOW, wait_for_code(&listener, &state))
            .await
            .map_err(|_| failure("Sign-in wasn't finished. Try again."))??;
        let tokens = self
            .token_request(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("client_id", self.config.client_id),
                ("code_verifier", &verifier),
                ("resource", &self.config.audience),
            ])
            .await?;
        {
            // A refresh still in flight for the old sign-in must not overwrite this one.
            let _refreshing = self.refreshing.lock().await;
            self.keep(Some(tokens)).await;
        }
        self.refresh_account().await
    }

    async fn token_request(&self, form: &[(&str, &str)]) -> Result<Tokens> {
        let response = self
            .client
            .post(self.config.issuer_path("/oauth/token")?)
            .form(form)
            .send()
            .await
            .map_err(|_| failure("Takeaway couldn't reach sign-in. Check your connection."))?;
        if response.status() == StatusCode::BAD_REQUEST
            || response.status() == StatusCode::UNAUTHORIZED
        {
            return Err(failure("Sign in again to continue."));
        }
        if !response.status().is_success() {
            return Err(failure("Sign-in didn't work. Try again."));
        }
        let body: TokenResponse = response
            .json()
            .await
            .map_err(|_| failure("Sign-in didn't work. Try again."))?;
        Ok(Tokens {
            access_token: body.access_token,
            refresh_token: body.refresh_token,
            expires_at: now() + body.expires_in.unwrap_or(600),
        })
    }

    async fn keep(&self, tokens: Option<Tokens>) {
        // Memory first: a refresh has already spent the old refresh token, so a failed Keychain
        // write must not lose the new one.
        let saved = tokens.as_ref().map(serde_json::to_string);
        *self.tokens.lock().await = tokens;
        let result = match saved {
            Some(Ok(saved)) => {
                self.store
                    .write(TOKENS_KEY.into(), Zeroizing::new(saved))
                    .await
            }
            Some(Err(_)) => Err(failure("Takeaway couldn't save your sign-in.")),
            None => self.store.remove(TOKENS_KEY.into()).await,
        };
        if let Err(error) = result {
            tracing::warn!(%error, "sign-in was not saved to the Keychain");
        }
    }

    /// A token that is good for at least a minute, refreshed when it is about to run out.
    pub async fn access_token(&self) -> Result<String> {
        self.renewed_token(None).await
    }

    /// Like `access_token`, but also refreshes when the current token is `rejected`.
    async fn renewed_token(&self, rejected: Option<&str>) -> Result<String> {
        let _refreshing = self.refreshing.lock().await;
        // Read after the lock, so a caller that waited sees the token the other one renewed.
        let current = self.tokens.lock().await.clone();
        let Some(current) = current else {
            return Err(failure("Sign in to continue"));
        };
        if current.expires_at > now() + REFRESH_EARLY_SECONDS
            && rejected != Some(current.access_token.as_str())
        {
            return Ok(current.access_token);
        }
        let Some(refresh) = current.refresh_token.as_deref() else {
            self.forget().await;
            return Err(failure("Sign in again to continue."));
        };
        match self
            .token_request(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", self.config.client_id),
                ("resource", &self.config.audience),
            ])
            .await
        {
            Ok(mut renewed) => {
                // A refresh that returns no new refresh token keeps the old one.
                if renewed.refresh_token.is_none() {
                    renewed.refresh_token = current.refresh_token;
                }
                let token = renewed.access_token.clone();
                self.keep(Some(renewed)).await;
                Ok(token)
            }
            Err(error) => {
                // Signed out elsewhere, or the session ended: forget it here too.
                if error.to_string().contains("Sign in again") {
                    self.forget().await;
                }
                Err(error)
            }
        }
    }

    async fn forget(&self) {
        *self.google.lock().await = None;
        *self.outlook.lock().await = None;
        self.keep(None).await;
        self.account.send_replace(Account::default());
    }

    /// The person's referral link and what it has earned.
    pub async fn referral(&self) -> Result<Referral> {
        self.api(reqwest::Method::GET, "/referrals").await
    }

    /// Emails the referral link to these people.
    pub async fn invite(&self, emails: Vec<String>) -> Result<InviteResult> {
        self.api_with(
            reqwest::Method::POST,
            "/invites",
            Some(serde_json::json!({ "emails": emails })),
        )
        .await
    }

    async fn api<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<T> {
        self.api_with(method, path, None).await
    }

    async fn api_with<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        let mut token = self.access_token().await?;
        let mut retried = false;
        let response = loop {
            let mut request = self
                .client
                .request(method.clone(), self.config.api_path(path)?)
                .bearer_auth(&token);
            if let Some(body) = &body {
                request = request.json(body);
            }
            let response = request.send().await.map_err(|_| {
                failure("Takeaway couldn't reach its server. Check your connection.")
            })?;
            if response.status() != StatusCode::UNAUTHORIZED {
                break response;
            }
            // A refused token may just be stale: refresh once and retry. Only a refused refresh
            // forgets the sign-in.
            if retried {
                return Err(failure("Sign in again to continue."));
            }
            retried = true;
            token = self.renewed_token(Some(&token)).await?;
        };
        if !response.status().is_success() {
            return Err(failure("Takeaway's server didn't answer. Try again."));
        }
        response
            .json()
            .await
            .map_err(|_| failure("Takeaway's server sent an answer it couldn't read."))
    }

    /// Loads who is signed in and their plan, and starts the trial for a new account.
    pub async fn refresh_account(&self) -> Result<()> {
        if self.tokens.lock().await.is_none() {
            self.account.send_replace(Account::default());
            return Ok(());
        }
        let me: Me = self.api(reqwest::Method::GET, "/me").await?;
        let mut allowance: Allowance = self.api(reqwest::Method::GET, "/allowance").await?;
        // Unknown counts as available: an older service only says by starting it or not.
        if allowance.plan == NO_PLAN
            && allowance.trial_available != Some(false)
            && let Ok(started) = self.api::<Allowance>(reqwest::Method::POST, "/trial").await
        {
            allowance = started;
            // A start that comes back with no plan means the trial was used.
            if allowance.status == NO_PLAN {
                allowance.trial_available = Some(false);
            }
        }
        self.account.send_replace(account_from(&me, &allowance));
        Ok(())
    }

    /// Ends this sign-in at the platform (RFC 7009) and forgets it here.
    pub async fn sign_out(&self) -> Result<()> {
        // Waits out a refresh in flight, so it can't write the session back after we forget it.
        let _refreshing = self.refreshing.lock().await;
        let refresh = self
            .tokens
            .lock()
            .await
            .as_ref()
            .and_then(|tokens| tokens.refresh_token.clone());
        if let (Some(refresh), Ok(url)) = (refresh, self.config.issuer_path("/oauth/token")) {
            // Best effort: signing out here must work offline too.
            let _ = self
                .client
                .post(url)
                .form(&[
                    ("token", refresh.as_str()),
                    ("client_id", self.config.client_id),
                ])
                .send()
                .await;
        }
        self.forget().await;
        Ok(())
    }

    /// A Google token for reading calendars, from the platform, kept until a minute before it
    /// runs out. Meeting data then goes straight from Google to this Mac.
    pub async fn google_calendar(&self) -> Result<GoogleCalendar> {
        match self
            .calendar_token(&self.google, "/google/calendar-token")
            .await?
        {
            Ok(token) => Ok(GoogleCalendar::Token(token)),
            Err(StatusCode::CONFLICT) => Ok(GoogleCalendar::NotConnected),
            Err(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Ok(GoogleCalendar::SignIn),
            Err(_) => Err(failure("Google Calendar didn't answer. Try again soon.")),
        }
    }

    /// A Microsoft Graph token for reading calendars, kept the same way as Google's.
    pub async fn outlook_calendar(&self) -> Result<OutlookCalendar> {
        match self
            .calendar_token(&self.outlook, "/microsoft/calendar-token")
            .await?
        {
            Ok(token) => Ok(OutlookCalendar::Token(token)),
            Err(StatusCode::CONFLICT) => Ok(OutlookCalendar::NotConnected),
            Err(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => Ok(OutlookCalendar::SignIn),
            Err(StatusCode::NOT_FOUND) => Ok(OutlookCalendar::Unavailable),
            Err(_) => Err(failure("Outlook calendar didn't answer. Try again soon.")),
        }
    }

    /// The calendar token at `path`, cached in `slot`, or the platform's refusal. Not signed in
    /// counts as a 401.
    async fn calendar_token(
        &self,
        slot: &Mutex<Option<(String, u64)>>,
        path: &str,
    ) -> Result<std::result::Result<String, StatusCode>> {
        let mut cached = slot.lock().await;
        if let Some((token, expires_at)) = cached.as_ref()
            && *expires_at > now() + 60
        {
            return Ok(Ok(token.clone()));
        }
        *cached = None;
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
        *cached = Some((granted.access_token.clone(), granted.expires_at));
        Ok(Ok(granted.access_token))
    }

    /// Google rejected the token: it was revoked, so ask the platform again next time.
    pub async fn forget_google_calendar(&self) {
        *self.google.lock().await = None;
    }

    /// Microsoft rejected the token, so ask the platform again next time.
    pub async fn forget_outlook_calendar(&self) {
        *self.outlook.lock().await = None;
    }

    /// Where the person connects a Google Calendar to their account.
    pub fn google_connect_url(&self) -> Result<Url> {
        self.config
            .issuer
            .join("/google/connect?return=/account/google")
            .map_err(|_| failure("Invalid sign-in address"))
    }

    /// Where the person connects an Outlook calendar to their account.
    pub fn outlook_connect_url(&self) -> Result<Url> {
        self.config
            .issuer
            .join("/microsoft/connect?return=/account/microsoft")
            .map_err(|_| failure("Invalid sign-in address"))
    }

    /// What a hosted provider needs: a fresh token, and what the plan has left.
    pub async fn provider_access(&self) -> Result<CloudAccess> {
        let access_token = self.access_token().await?;
        // Right after launch the plan may not be loaded yet; an unloaded plan isn't an empty one.
        if self.account().claims.is_none() {
            let _ = self.refresh_account().await;
        }
        let account = self.account();
        Ok(CloudAccess {
            access_token,
            user_id: account
                .user
                .as_ref()
                .map(|user| user.id.to_string())
                .unwrap_or_default(),
            speech: account.has(TRANSCRIPTION),
            language: account.has(LANGUAGE),
        })
    }
}

/// Serves the loopback redirect until the browser returns with our state.
/// `GET /referrals`: the link to share and what it has earned so far.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Referral {
    pub link: String,
    pub joined: u32,
    pub paying: u32,
    #[serde(default)]
    pub pending: u32,
    pub months_earned: u32,
    pub months_cap: u32,
}

/// `POST /invites`: how many emails went out, and why the rest didn't.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub struct InviteResult {
    pub sent: u32,
    #[serde(default)]
    pub skipped: Vec<SkippedInvite>,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct SkippedInvite {
    pub email: String,
    pub reason: String,
}

async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|_| failure("Sign-in wasn't finished. Try again."))?;
        let mut buffer = vec![0u8; 8192];
        let read = stream.read(&mut buffer).await.unwrap_or(0);
        let request = String::from_utf8_lossy(&buffer[..read]);
        let outcome = parse_callback(request.lines().next().unwrap_or_default(), state);
        let (status, page) = match &outcome {
            Callback::Code(_) => ("200 OK", SIGNED_IN_PAGE),
            Callback::Refused => ("400 Bad Request", FAILED_PAGE),
            Callback::Ignored => ("404 Not Found", ""),
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        let _ = stream.write_all(reply.as_bytes()).await;
        let _ = stream.shutdown().await;
        match outcome {
            Callback::Code(code) => return Ok(code),
            Callback::Refused => return Err(failure("Sign-in wasn't finished. Try again.")),
            Callback::Ignored => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::future::BoxFuture;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, header, method, path},
    };

    use super::*;

    #[derive(Default)]
    struct MemoryStore(
        std::sync::Mutex<Option<String>>,
        std::sync::atomic::AtomicBool,
    );

    impl SecureStore for MemoryStore {
        fn read(&self, _: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
            let value = self.0.lock().unwrap().clone().map(Zeroizing::new);
            Box::pin(async move { Ok(value) })
        }
        fn write(&self, _: String, value: Zeroizing<String>) -> BoxFuture<'static, Result<()>> {
            if self.1.load(Ordering::SeqCst) {
                return Box::pin(async { Err(failure("locked")) });
            }
            *self.0.lock().unwrap() = Some(value.to_string());
            Box::pin(async { Ok(()) })
        }
        fn remove(&self, _: String) -> BoxFuture<'static, Result<()>> {
            *self.0.lock().unwrap() = None;
            Box::pin(async { Ok(()) })
        }
    }

    fn allowance(plan: &str, status: &str, left: u32) -> serde_json::Value {
        serde_json::json!({
            "plan": plan, "status": status,
            "period": { "start": "2026-12-01T00:00:00Z", "end": "2099-01-01T00:00:00Z" },
            "limits": { "transcribe_seconds": 7200 }, "used": {},
            "remaining": { "transcribe_seconds": left }, "asOf": "2026-12-06T00:00:00Z"
        })
    }

    async fn platform(server: &MockServer, store: Arc<MemoryStore>) -> Arc<Platform> {
        let config = Config::new(&server.uri(), &server.uri(), None).unwrap();
        Platform::new(config, store).await
    }

    #[test]
    fn the_callback_needs_our_path_our_state_and_a_code() {
        let line = |target: &str| format!("GET {target} HTTP/1.1");
        assert_eq!(
            parse_callback(&line("/callback?code=abc&state=s1"), "s1"),
            Callback::Code("abc".into())
        );
        assert_eq!(
            parse_callback(&line("/callback?code=abc&state=other"), "s1"),
            Callback::Ignored
        );
        assert_eq!(
            parse_callback(&line("/favicon.ico"), "s1"),
            Callback::Ignored
        );
        assert_eq!(
            parse_callback(&line("/callback?error=access_denied&state=s1"), "s1"),
            Callback::Refused
        );
        assert_eq!(
            parse_callback("POST /callback?code=abc&state=s1 HTTP/1.1", "s1"),
            Callback::Ignored
        );
        let long = "x".repeat(3000);
        assert_eq!(
            parse_callback(&line(&format!("/callback?code={long}&state=s1")), "s1"),
            Callback::Refused
        );
    }

    #[test]
    fn the_challenge_is_the_sha256_of_the_verifier() {
        let (verifier, challenge) = pkce();
        assert_eq!(verifier.len(), 43);
        assert_eq!(
            challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
        );
        assert_ne!(pkce().0, verifier);
    }

    #[test]
    fn only_https_or_loopback_addresses_are_accepted() {
        assert!(
            Config::new(
                "https://account.example.com",
                "https://api.example.com",
                None
            )
            .is_some()
        );
        assert!(Config::new("http://localhost:8790", "http://127.0.0.1:8787", None).is_some());
        assert!(
            Config::new(
                "http://account.example.com",
                "https://api.example.com",
                None
            )
            .is_none()
        );
        assert_eq!(
            Config::new(
                "https://a.example.com",
                "https://b.example.com",
                Some(Channel::Stable)
            )
            .unwrap()
            .client_id,
            "takeaway-desktop"
        );
    }

    #[tokio::test]
    async fn signing_in_exchanges_the_code_with_pkce_and_starts_the_trial() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code=the-code"))
            .and(body_string_contains("code_verifier="))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 600
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": "usr_1", "email": "sam@example.com", "name": null }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(allowance("none", "none", 0)))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/trial"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("Trial", "trialing", 7200)),
            )
            .expect(1)
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        let platform = platform(&server, store.clone()).await;

        // The "browser": follow the authorize link's redirect_uri back with the code and state.
        let opened = Arc::new(AtomicUsize::new(0));
        let count = opened.clone();
        platform
            .sign_in(None, |url| async move {
                count.fetch_add(1, Ordering::SeqCst);
                let param = |name: &str| {
                    url.query_pairs()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.into_owned())
                        .unwrap()
                };
                assert_eq!(url.path(), "/authorize");
                assert_eq!(param("code_challenge_method"), "S256");
                assert_eq!(param("resource"), AUDIENCE);
                assert_eq!(param("client_id"), "takeaway-desktop-dev");
                let back = format!(
                    "{}?code=the-code&state={}",
                    param("redirect_uri"),
                    param("state")
                );
                tokio::spawn(async move {
                    let page = reqwest::get(back).await.unwrap().text().await.unwrap();
                    assert!(page.contains("You're signed in."));
                });
                Ok(())
            })
            .await
            .unwrap();

        assert_eq!(opened.load(Ordering::SeqCst), 1);
        let account = platform.account();
        assert_eq!(account.user.unwrap().id.as_ref(), "usr_1");
        assert!(account.claims.unwrap().trial_days_left(0).is_some());
        assert!(
            store
                .0
                .lock()
                .unwrap()
                .as_deref()
                .unwrap()
                .contains("refresh-1")
        );
        let access = platform.provider_access().await.unwrap();
        assert!(access.speech && !access.language);
        assert_eq!(access.user_id, "usr_1");
    }

    #[tokio::test]
    async fn the_trial_starts_only_while_available_and_a_refused_start_offers_checkout() {
        use crate::product::account::Offer;
        // (trialAvailable, what startTrial returns, starts asked for, the offer after)
        let cases = [
            (Some(true), allowance("trial", "trialing", 7200), 1, None),
            (
                Some(false),
                serde_json::Value::Null,
                0,
                Some(Offer::Checkout),
            ),
            (None, allowance("none", "none", 0), 1, Some(Offer::Checkout)),
        ];
        for (available, started, starts, offer) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/me"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
                )
                .mount(&server)
                .await;
            let mut none = allowance("none", "none", 0);
            if let Some(available) = available {
                none["trialAvailable"] = available.into();
            }
            Mock::given(method("GET"))
                .and(path("/allowance"))
                .respond_with(ResponseTemplate::new(200).set_body_json(none))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/trial"))
                .respond_with(ResponseTemplate::new(200).set_body_json(started))
                .expect(starts)
                .mount(&server)
                .await;
            let store = Arc::new(MemoryStore::default());
            *store.0.lock().unwrap() = Some(
                serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
            );
            let platform = platform(&server, store).await;
            platform.refresh_account().await.unwrap();
            let claims = platform.account().claims.unwrap();
            assert_eq!(claims.offer(), offer, "trialAvailable {available:?}");
            assert_eq!(claims.trial(), available == Some(true));
        }
    }

    #[tokio::test]
    async fn an_expired_token_is_refreshed_and_a_refused_refresh_signs_out() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
                .to_string(),
        );
        let refresh = Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "access_token": "new", "expires_in": 1 })),
            )
            .mount_as_scoped(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        assert_eq!(platform.access_token().await.unwrap(), "new");
        assert!(
            store
                .0
                .lock()
                .unwrap()
                .as_deref()
                .unwrap()
                .contains("refresh-1")
        );
        drop(refresh);

        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({ "error": "invalid_grant" })),
            )
            .mount(&server)
            .await;
        assert!(platform.access_token().await.is_err());
        assert!(
            store.0.lock().unwrap().is_none(),
            "the sign-in is forgotten"
        );
        assert!(!platform.account().signed_in());
    }

    #[tokio::test]
    async fn a_refresh_whose_keychain_write_fails_keeps_the_new_tokens() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
                .to_string(),
        );
        store.1.store(true, Ordering::SeqCst);
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("refresh_token=refresh-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "new", "refresh_token": "refresh-2", "expires_in": 1
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("refresh_token=refresh-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "newer", "refresh_token": "refresh-3", "expires_in": 600
            })))
            .expect(1)
            .mount(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        assert_eq!(platform.access_token().await.unwrap(), "new");
        assert_eq!(platform.access_token().await.unwrap(), "newer");
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_refresh() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
                .to_string(),
        );
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("refresh_token=refresh-1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_millis(100))
                    .set_body_json(serde_json::json!({
                        "access_token": "new", "refresh_token": "refresh-2", "expires_in": 600
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        let (first, second) = tokio::join!(platform.access_token(), platform.access_token());
        assert_eq!(
            (first.unwrap(), second.unwrap()),
            ("new".into(), "new".into())
        );
        assert!(
            store
                .0
                .lock()
                .unwrap()
                .as_deref()
                .unwrap()
                .contains("refresh-2")
        );
    }

    #[tokio::test]
    async fn a_refused_api_token_is_refreshed_once_and_the_call_retried() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "revoked", "refresh_token": "refresh-1", "expires_at": now() + 3600 })
                .to_string(),
        );
        Mock::given(method("GET"))
            .and(path("/referrals"))
            .and(header("authorization", "Bearer revoked"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "access_token": "new", "expires_in": 600 })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/referrals"))
            .and(header("authorization", "Bearer new"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ok": true })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        let answer: serde_json::Value = platform
            .api(reqwest::Method::GET, "/referrals")
            .await
            .unwrap();
        assert_eq!(answer["ok"], true);
        assert!(
            store
                .0
                .lock()
                .unwrap()
                .as_deref()
                .unwrap()
                .contains("refresh-1"),
            "the sign-in is kept"
        );
    }

    #[tokio::test]
    async fn the_google_calendar_token_is_cached_and_refusals_say_what_to_do() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "ours", "expires_at": now() + 3600 }).to_string(),
        );
        let platform = platform(&server, store).await;
        let granted = Mock::given(method("POST"))
            .and(path("/google/calendar-token"))
            .and(header("authorization", "Bearer ours"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "access_token": "google", "expires_at": now() + 3600 }),
            ))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        for _ in 0..2 {
            assert_eq!(
                platform.google_calendar().await.unwrap(),
                GoogleCalendar::Token("google".into())
            );
        }
        drop(granted);

        // Google refused the token, so the next call asks the platform, which says it's gone.
        platform.forget_google_calendar().await;
        let gone = Mock::given(method("POST"))
            .and(path("/google/calendar-token"))
            .respond_with(ResponseTemplate::new(409))
            .mount_as_scoped(&server)
            .await;
        assert_eq!(
            platform.google_calendar().await.unwrap(),
            GoogleCalendar::NotConnected
        );
        drop(gone);
        // A token from before Takeaway asked for calendar access means signing in again.
        Mock::given(method("POST"))
            .and(path("/google/calendar-token"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        assert_eq!(
            platform.google_calendar().await.unwrap(),
            GoogleCalendar::SignIn
        );
    }

    #[tokio::test]
    async fn the_outlook_calendar_token_is_cached_and_refusals_say_what_to_do() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "ours", "expires_at": now() + 3600 }).to_string(),
        );
        let platform = platform(&server, store).await;
        let granted = Mock::given(method("POST"))
            .and(path("/microsoft/calendar-token"))
            .and(header("authorization", "Bearer ours"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "access_token": "graph", "expires_at": now() + 3600 }),
            ))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        for _ in 0..2 {
            assert_eq!(
                platform.outlook_calendar().await.unwrap(),
                OutlookCalendar::Token("graph".into())
            );
        }
        drop(granted);

        platform.forget_outlook_calendar().await;
        for (status, expected) in [
            (409, OutlookCalendar::NotConnected),
            (401, OutlookCalendar::SignIn),
            (403, OutlookCalendar::SignIn),
            (404, OutlookCalendar::Unavailable),
        ] {
            let refused = Mock::given(method("POST"))
                .and(path("/microsoft/calendar-token"))
                .respond_with(ResponseTemplate::new(status))
                .mount_as_scoped(&server)
                .await;
            assert_eq!(platform.outlook_calendar().await.unwrap(), expected);
            drop(refused);
        }
        Mock::given(method("POST"))
            .and(path("/microsoft/calendar-token"))
            .respond_with(ResponseTemplate::new(502))
            .mount(&server)
            .await;
        assert!(platform.outlook_calendar().await.is_err());
    }

    #[tokio::test]
    async fn signing_out_revokes_the_refresh_token_and_forgets_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("token=refresh-1"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "refresh_token": "refresh-1", "expires_at": u64::MAX / 2 })
                .to_string(),
        );
        let platform = platform(&server, store.clone()).await;
        platform.sign_out().await.unwrap();
        assert!(store.0.lock().unwrap().is_none());
        assert!(platform.access_token().await.is_err());
    }

    #[tokio::test]
    async fn signing_out_during_a_refresh_does_not_bring_the_session_back() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_millis(300))
                    .set_body_json(serde_json::json!({
                        "access_token": "new", "refresh_token": "refresh-2", "expires_in": 600
                    })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
                .to_string(),
        );
        let platform = Arc::new(platform(&server, store.clone()).await);
        let refreshing = tokio::spawn({
            let platform = platform.clone();
            async move { platform.access_token().await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        platform.sign_out().await.unwrap();
        let _ = refreshing.await;
        assert!(store.0.lock().unwrap().is_none());
        assert!(platform.access_token().await.is_err());
    }
}
