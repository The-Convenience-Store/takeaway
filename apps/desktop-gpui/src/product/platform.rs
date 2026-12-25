//! Sign-in and plan through the Convenience Store platform.
//!
//! Sign-in is OAuth 2.1 authorization code with PKCE in the person's browser. The code comes
//! back to a loopback listener on this computer, and the platform shows one Allow click every
//! time, because another app could catch a loopback redirect. Tokens live in the secure store.
//! The plan and what's left come from Takeaway's API (`/me`, `/allowance`), which checks the
//! token itself.

use std::{
    fs::{File, OpenOptions, TryLockError},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use desktop_runtime::{Result, ServiceError};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use takeaway_desktop_identity::Channel;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{Mutex, watch},
};
use zeroize::Zeroizing;

use super::{
    account::{Account, Claims, LANGUAGE, NO_PLAN, TRANSCRIPTION, TrialTier, User},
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
/// How long after checkout opens a return to the app still reads the plan, since the payment
/// webhook can land well after the browser tab closes.
const CHECKOUT_WINDOW: Duration = Duration::from_secs(30 * 60);
/// Refresh this long before the access token runs out.
const REFRESH_EARLY_SECONDS: u64 = 60;
/// Longer than one token request can take, so a live holder is always waited out.
const SESSION_LOCK_WAIT: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(45)
};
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

/// Where the platform is. Both addresses come from the build, and a sandbox, dev or nightly
/// build also takes them from the environment at run time. Without them the app has no hosted
/// sign-in.
#[derive(Clone, Debug)]
pub struct Config {
    pub issuer: Url,
    pub api: Url,
    /// What tokens are asked for. It must match the API's `AUDIENCE`.
    pub audience: String,
    pub client_id: &'static str,
    /// A file every process of this channel locks while it changes the stored session. The
    /// platform rotates the refresh token on each use, so two processes refreshing the same one
    /// would leave one of them holding a dead token.
    pub session_lock: Option<PathBuf>,
}

impl Config {
    pub fn from_env(channel: Option<Channel>) -> Option<Self> {
        Self::from_sources(channel, crate::platform::package::channel(), |name| {
            std::env::var(name).ok()
        })
    }

    fn from_sources(
        channel: Option<Channel>,
        compiled: Option<Channel>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        // Staging and stable builds sign in only where they were built to, so a variable set
        // on the Mac can't send sign-in and tokens elsewhere.
        let overridable = !matches!(compiled, Some(Channel::Staging | Channel::Stable));
        let read = |name: &str, built: Option<&'static str>| {
            overridable
                .then(|| env(name))
                .flatten()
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
            session_lock: None,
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
    /// Set when the plan is a seat on a team's plan.
    #[serde(default, rename = "teamId")]
    pub team_id: Option<String>,
    /// Which trial the email earned, while it runs or when one was refused at start.
    #[serde(default)]
    pub trial: Option<TrialTier>,
}

mod ids;
mod switch;
use ids::{pkce, trial_device};

/// When checkout opened and the plan and status then.
type PendingCheckout = Option<(std::time::Instant, Option<(String, String)>)>;

fn plan_of(account: &Account) -> Option<(String, String)> {
    let claims = account.claims.as_ref()?;
    Some((claims.plan.clone(), claims.status.clone()))
}

/// What to say for Platform's busy refusal, which carries no allowance (contract `admitWork`
/// `rate_limited`), so it never reads as a plan with nothing left. `signed_out` is handled with
/// the refused tokens in `api_with`.
fn refusal(body: &serde_json::Value) -> Option<&'static str> {
    (body["ok"] == false && body["reason"] == "rate_limited")
        .then_some(crate::product::account::UNAVAILABLE)
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Period {
    #[serde(default)]
    pub end: String,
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
            team_id: allowance.team_id.clone(),
            tier: allowance.trial.clone(),
        }),
        stored_sign_in: true,
    }
}

impl Allowance {
    /// The account of a person signed in with this allowance.
    pub fn account(&self, id: &str, email: Option<&str>) -> Account {
        let me = Me {
            id: id.into(),
            email: email.map(Into::into),
        };
        account_from(&me, self)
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
    /// Counts sign-ins and sign-outs: an answer asked for under an earlier one is dropped.
    sessions: std::sync::atomic::AtomicU64,
    /// The server ended the session: signed out, but not by the person.
    refused: std::sync::atomic::AtomicBool,
    /// One sign-in at a time.
    signing_in: Mutex<()>,
    /// The waiting sign-in's page, without a provider, so a second click can open it again.
    sign_in_url: std::sync::Mutex<Option<Url>>,
    account: watch::Sender<Account>,
    /// Google's short-lived calendar token and when it runs out, in Unix seconds.
    google: Mutex<Option<(String, u64)>>,
    /// The same for Microsoft Graph.
    outlook: Mutex<Option<(String, u64)>>,
    /// When the plan was last asked for, so rechecks stay occasional.
    checked_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// Set by the grow page: every return reads the plan until the small trial has grown, since
    /// the emailed link may be tapped after an earlier return.
    grow_pending: std::sync::atomic::AtomicBool,
    /// Set when checkout opens, with the plan and status then: returns read the plan until it
    /// changes or [`CHECKOUT_WINDOW`] ends.
    checkout: std::sync::Mutex<PendingCheckout>,
    /// The billing page last opened was checkout, not the portal.
    pub from_checkout: std::sync::atomic::AtomicBool,
    /// Reads the machine's own ID for the trial key. Swapped in tests.
    machine_uid: fn() -> Option<String>,
    /// The refresh token last read from or written to the store, to tell a session another
    /// process saved from one this process failed to save.
    in_store: std::sync::Mutex<Option<String>>,
    /// The refresh token the server last gave this process. A process without the session lock
    /// can save a token the server has since dropped over it, so a refused stored token falls
    /// back to this one before the session is forgotten.
    issued: std::sync::Mutex<Option<String>>,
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
    /// Google calendars aren't offered here.
    Unavailable,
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
        let read = store.read(TOKENS_KEY.into()).await;
        let tokens: Option<Tokens> = match &read {
            Ok(Some(saved)) => serde_json::from_str(saved).ok(),
            _ => None,
        };
        // A Keychain that can't be read isn't a sign-out, so the app still opens.
        let account = Account {
            stored_sign_in: tokens.is_some() || read.is_err(),
            ..Account::default()
        };
        let in_store = tokens
            .as_ref()
            .and_then(|tokens| tokens.refresh_token.clone());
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
            refused: Default::default(),
            sessions: Default::default(),
            signing_in: Mutex::new(()),
            sign_in_url: std::sync::Mutex::new(None),
            account: watch::channel(account).0,
            google: Mutex::new(None),
            outlook: Mutex::new(None),
            checked_at: std::sync::Mutex::new(None),
            grow_pending: std::sync::atomic::AtomicBool::new(false),
            checkout: std::sync::Mutex::new(None),
            from_checkout: Default::default(),
            machine_uid: takeaway_host::machine_uid,
            in_store: std::sync::Mutex::new(in_store),
            issued: std::sync::Mutex::new(None),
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
            return self.reopen_sign_in(provider, open).await;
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
        *self.sign_in_page() = Some(url.clone());
        if let Some(provider) = provider {
            url.query_pairs_mut().append_pair("provider", provider);
        }
        let waited = async {
            open(url).await?;
            tokio::time::timeout(SIGN_IN_WINDOW, wait_for_code(&listener, &state))
                .await
                .map_err(|_| failure("Sign-in wasn't finished. Try again."))?
        }
        .await;
        *self.sign_in_page() = None;
        let code = waited?;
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
        self.switched(tokens).await;
        self.refresh_account().await
    }

    fn sign_in_page(&self) -> std::sync::MutexGuard<'_, Option<Url>> {
        self.sign_in_url
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A second sign-in while one waits, e.g. after the tab was closed: opens the waiting page
    /// again, for this provider, and returns at once. The first sign-in finishes the job; waiting
    /// here would hold a service slot for up to SIGN_IN_WINDOW per click.
    async fn reopen_sign_in<F>(
        &self,
        provider: Option<&str>,
        open: impl FnOnce(Url) -> F,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<()>>,
    {
        let Some(mut url) = self.sign_in_page().clone() else {
            return Err(failure("Sign-in is already open in your browser."));
        };
        if let Some(provider) = provider {
            url.query_pairs_mut().append_pair("provider", provider);
        }
        open(url).await
    }

    /// What the issuer's refusal of a token request says. renewed_token recognises a refusal by
    /// it, so the two can't drift apart if the wording changes.
    const REFRESH_REFUSED: &'static str = "Sign in again to continue.";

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
            return Err(failure(Self::REFRESH_REFUSED));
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
        let stored = tokens.is_some();
        let refresh = tokens
            .as_ref()
            .and_then(|tokens| tokens.refresh_token.clone());
        *self.tokens.lock().await = tokens;
        *self
            .issued
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = refresh.clone();
        self.account.send_if_modified(|account| {
            std::mem::replace(&mut account.stored_sign_in, stored) != stored
        });
        let result = match saved {
            // Tried twice: a session saved only in memory makes other processes spend the
            // replaced token, which ends the session.
            Some(Ok(saved)) => match self
                .store
                .write(TOKENS_KEY.into(), Zeroizing::new(saved.clone()))
                .await
            {
                Ok(()) => Ok(()),
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    self.store
                        .write(TOKENS_KEY.into(), Zeroizing::new(saved))
                        .await
                }
            },
            Some(Err(_)) => Err(failure("Takeaway couldn't save your sign-in.")),
            None => self.store.remove(TOKENS_KEY.into()).await,
        };
        match result {
            Ok(()) => *self.in_store_slot() = refresh,
            Err(error) => tracing::warn!(%error, "sign-in was not saved to the Keychain"),
        }
    }

    fn in_store_slot(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.in_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The session as the store holds it now, perhaps saved by another process.
    /// The same read, without ever a Keychain dialog: for the renewals the app makes on its own,
    /// so a locked Keychain never asks again on every retry pass.
    async fn stored_quietly(&self) -> Result<Option<Tokens>> {
        Self::parse_stored(self.store.read_quietly(TOKENS_KEY.into()).await?)
    }

    fn parse_stored(saved: Option<Zeroizing<String>>) -> Result<Option<Tokens>> {
        saved
            .map(|saved| serde_json::from_str(&saved))
            .transpose()
            // A torn or corrupt value is unreadable, not signed out.
            .map_err(|_| failure("Takeaway couldn't read your sign-in."))
    }

    async fn stored(&self) -> Result<Option<Tokens>> {
        Self::parse_stored(self.store.read(TOKENS_KEY.into()).await?)
    }

    /// Takes up a session another process saved, without writing it back.
    async fn adopt(&self, stored: Tokens) -> Tokens {
        *self.in_store_slot() = stored.refresh_token.clone();
        *self.tokens.lock().await = Some(stored.clone());
        stored
    }

    /// Holds this channel's session lock until dropped. `None` without a lock file, or after
    /// waiting out a holder that never lets go, so a broken lock can't block sign-in.
    async fn session_lock(&self) -> Option<File> {
        let path = self.config.session_lock.as_ref()?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .inspect_err(|error| tracing::warn!(%error, "session lock could not be opened"))
            .ok()?;
        let deadline = Instant::now() + SESSION_LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Some(file),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => {
                    tracing::warn!(%error, "session lock was not taken");
                    return None;
                }
            }
        }
    }

    /// No sign-in is stored. Callers answer at once instead of queuing work that only finds
    /// this out.
    pub fn signed_out(&self) -> bool {
        self.tokens.try_lock().is_ok_and(|tokens| tokens.is_none())
    }

    /// Whether the last sign-out was the server ending the session.
    pub fn session_refused(&self) -> bool {
        self.refused.load(std::sync::atomic::Ordering::Acquire)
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
        let mut current = match current {
            Some(current) => current,
            // The Keychain holds a session it couldn't hand over (locked at launch, access not
            // yet allowed): ask it again each time, never caching it as missing. Until a read
            // works it's busy, waited out, not a sign-out.
            None if self.account().stored_sign_in => match self.stored_quietly().await {
                Ok(Some(stored)) => self.adopt(stored).await,
                _ => return Err(ServiceError::Busy),
            },
            None => return Err(ServiceError::SignedOut("Sign in to continue".into())),
        };
        let usable = |tokens: &Tokens| {
            tokens.expires_at > now() + REFRESH_EARLY_SECONDS
                && rejected != Some(tokens.access_token.as_str())
        };
        if usable(&current) {
            return Ok(current.access_token);
        }
        // Other processes of this channel share the stored session: refresh one at a time, and
        // take up a session another one already renewed instead of spending its old token.
        let session = self.session_lock().await;
        // Never refresh without the lock: the platform ends the whole session when a replaced
        // refresh token comes back (it reads as stolen), so waiting is safer than racing.
        if session.is_none() && self.config.session_lock.is_some() {
            return Err(failure(crate::product::account::UNAVAILABLE));
        }
        let _session = session;
        if let Ok(Some(stored)) = self.stored().await
            && stored.refresh_token != *self.in_store_slot()
        {
            current = self.adopt(stored).await;
            if usable(&current) {
                return Ok(current.access_token);
            }
        }
        let mut adopted = false;
        let mut fell_back = false;
        loop {
            let Some(refresh) = current.refresh_token.clone() else {
                self.forget().await;
                return Err(ServiceError::SignedOut("Sign in again to continue.".into()));
            };
            let error = match self
                .token_request(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &refresh),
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
                    // Saved before the token is handed out, so a quit right after keeps it.
                    self.keep(Some(renewed)).await;
                    return Ok(token);
                }
                // Offline or a server fault: the session may still be good.
                Err(error) if error.to_string() != Self::REFRESH_REFUSED => return Err(error),
                Err(error) => error,
            };
            // Refused. A process without this lock may have spent the token and saved the next
            // one; only a store that still holds the refused token means the session ended.
            match self.stored().await {
                Ok(Some(stored)) if stored.refresh_token.as_deref() != Some(refresh.as_str()) => {
                    if adopted {
                        return Err(error);
                    }
                    adopted = true;
                    current = self.adopt(stored).await;
                    if usable(&current) {
                        return Ok(current.access_token);
                    }
                }
                // A store that can't be read isn't a sign-out.
                Err(_) => return Err(error),
                Ok(_) => {
                    let issued = self
                        .issued
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    if !fell_back && issued.is_some() && issued != Some(refresh) {
                        fell_back = true;
                        current.refresh_token = issued;
                        continue;
                    }
                    self.refused
                        .store(true, std::sync::atomic::Ordering::Release);
                    self.forget().await;
                    // The account refused the session itself: the one sign-out.
                    return Err(ServiceError::SignedOut(error.to_string().into()));
                }
            }
        }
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

    /// Files a problem report tied to the signed-in account through `POST /report`.
    pub async fn file_report(&self, report: &crate::telemetry::ProblemReportBody) -> Result<()> {
        let body = serde_json::to_value(report)
            .map_err(|_| failure("Couldn't prepare the report. Try again."))?;
        let _: serde_json::Value = self
            .api_with(reqwest::Method::POST, "/report", Some(body))
            .await?;
        Ok(())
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
        let unreadable = || failure("Takeaway's server sent an answer it couldn't read.");
        let answer = loop {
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
                if !response.status().is_success() {
                    return Err(failure("Takeaway's server didn't answer. Try again."));
                }
                let answer: serde_json::Value = response.json().await.map_err(|_| unreadable())?;
                // A `signed_out` refusal is a refused token too.
                if answer["ok"] != false || answer["reason"] != "signed_out" {
                    break answer;
                }
            }
            // A refused token may just be stale: refresh once and retry. Only a refused refresh
            // forgets the sign-in.
            if retried {
                return Err(failure("Sign in again to continue."));
            }
            retried = true;
            token = self.renewed_token(Some(&token)).await?;
        };
        refusal(&answer).map_or_else(
            || serde_json::from_value(answer).map_err(|_| unreadable()),
            |refused| Err(failure(refused)),
        )
    }

    /// Loads who is signed in and their plan, and starts the trial for a new account.
    pub async fn refresh_account(&self) -> Result<()> {
        let started = std::time::Instant::now();
        self.load_account().await?;
        // Only a load that worked counts as fresh, so a failed one is tried again soon.
        *self
            .checked_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(started);
        Ok(())
    }

    async fn load_account(&self) -> Result<()> {
        if self.tokens.lock().await.is_none() {
            self.account.send_modify(|account| {
                account.user = None;
                account.claims = None;
            });
            return Ok(());
        }
        let asked = self.session_number();
        // Independent reads, fetched together; `/me`'s error still wins, as when they ran in turn.
        let (me, allowance) = tokio::join!(
            self.api::<Me>(reqwest::Method::GET, "/me"),
            self.api::<Allowance>(reqwest::Method::GET, "/allowance"),
        );
        let me = me?;
        let mut allowance = allowance?;
        // Unknown counts as available: an older service only says by starting it or not.
        if allowance.plan == NO_PLAN
            && allowance.trial_available != Some(false)
            && let Ok(started) = self
                .api_with::<Allowance>(
                    reqwest::Method::POST,
                    "/trial",
                    Some(serde_json::json!({ "device": self.trial_device().await })),
                )
                .await
        {
            allowance = started;
            // A start that comes back with no plan means the trial was used.
            if allowance.status == NO_PLAN {
                allowance.trial_available = Some(false);
            }
        }
        // Held while publishing, so a sign-out during the load can't be undone by it.
        let tokens = self.tokens.lock().await;
        if tokens.is_some() && asked == self.session_number() {
            let account = account_from(&me, &allowance);
            if !account.claims.as_ref().is_some_and(Claims::small_trial) {
                self.grow_pending
                    .store(false, std::sync::atomic::Ordering::Relaxed);
            }
            let mut checkout = self.checkout_pending();
            if let Some((_, before)) = checkout.as_mut() {
                let now = plan_of(&account);
                // No plan was loaded when checkout opened: this first good read is the baseline.
                if before.is_none() {
                    *before = now;
                } else if now != *before {
                    *checkout = None;
                }
            }
            drop(checkout);
            self.account.send_replace(account);
            self.refused
                .store(false, std::sync::atomic::Ordering::Release);
        }
        Ok(())
    }

    /// This Mac's trial key, read off the async threads since `ioreg` is a process.
    async fn trial_device(&self) -> Option<String> {
        let read = self.machine_uid;
        tokio::task::spawn_blocking(read)
            .await
            .ok()
            .flatten()
            .and_then(|uid| trial_device(&uid))
    }

    /// Where a small trial grows: Platform's `growUrl` on its own site, else the page it names.
    pub fn grow_url(&self) -> Result<Url> {
        let issuer = &self.config.issuer;
        self.account()
            .claims
            .and_then(|claims| claims.tier?.grow_url)
            .and_then(|url| Url::parse(&url).ok())
            .filter(|url| url.origin() == issuer.origin())
            .map_or_else(
                || {
                    issuer
                        .join("/account/work-email?app=takeaway")
                        .map_err(|_| failure("Invalid sign-in address"))
                },
                Ok,
            )
    }

    /// Returns to the app read the plan again until the trial grows, e.g. after the browser
    /// added an email.
    pub fn recheck_on_return(&self) {
        self.grow_pending
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Checkout or the billing portal opened: returns read the plan until it changes, for up to [`CHECKOUT_WINDOW`].
    pub fn checkout_opened(&self) {
        let before = plan_of(&self.account());
        *self.checkout_pending() = Some((std::time::Instant::now(), before));
    }

    /// A billing page was opened and the plan hasn't changed since.
    pub fn awaiting_plan(&self) -> bool {
        self.checkout_pending().is_some()
    }

    fn checkout_pending(&self) -> std::sync::MutexGuard<'_, PendingCheckout> {
        let mut checkout = self
            .checkout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if checkout
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() >= CHECKOUT_WINDOW)
        {
            *checkout = None;
        }
        checkout
    }

    /// Reloads the plan unless it was asked for within `within`.
    pub async fn refresh_if_older(&self, within: Duration) -> Result<()> {
        let fresh = self
            .checked_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|at| at.elapsed() < within);
        if fresh
            && !self.grow_pending.load(std::sync::atomic::Ordering::Relaxed)
            && self.checkout_pending().is_none()
        {
            return Ok(());
        }
        self.refresh_account().await
    }

    /// Ends this sign-in at the platform (RFC 7009) and forgets it here.
    pub async fn sign_out(&self) -> Result<()> {
        // Waits out a refresh in flight, so it can't write the session back after we forget it.
        let _refreshing = self.refreshing.lock().await;
        let _session = self.session_lock().await;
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
        self.refused
            .store(false, std::sync::atomic::Ordering::Release);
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
            Err(StatusCode::NOT_FOUND) => Ok(GoogleCalendar::Unavailable),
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

    /// The team page, where the payer invites and removes people.
    pub fn team_url(&self) -> Result<Url> {
        self.config
            .issuer
            .join("/account/team?app=takeaway")
            .map_err(|_| failure("Invalid sign-in address"))
    }

    /// Where the person deletes their account, on the platform's site.
    pub fn delete_account_url(&self) -> Result<Url> {
        self.config.issuer_path("/account/delete")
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
        self.provider_access_refusing(None).await
    }

    /// The same, renewing the session when the server just refused `refused`: a cached token that
    /// is still in date is not handed back. Fails only when the renewal does (a real sign-out).
    pub async fn provider_access_refusing(&self, refused: Option<&str>) -> Result<CloudAccess> {
        let access_token = self.renewed_token(refused).await?;
        // Right after launch the plan may not be loaded yet; an unloaded plan isn't an empty one.
        // A spent one may have been bought since, on the website or after the checkout poll.
        let loaded = self.account();
        if loaded.claims.is_none() {
            // A failed load says so; it must not read as a plan with nothing left.
            self.refresh_account().await?;
        } else if !loaded.has(TRANSCRIPTION) || !loaded.has(LANGUAGE) {
            let _ = self.refresh_if_older(Duration::from_secs(60)).await;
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

const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);

async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|_| failure("Sign-in wasn't finished. Try again."))?;
        let mut buffer = vec![0u8; 8192];
        // A connection that sends nothing must not hold up the one carrying the code.
        let read = tokio::time::timeout(CALLBACK_READ_TIMEOUT, stream.read(&mut buffer))
            .await
            .ok()
            .and_then(|read| read.ok())
            .unwrap_or(0);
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
mod refused_tests;

#[cfg(test)]
mod tests {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::future::BoxFuture;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, header, method, path},
    };

    use super::*;

    #[derive(Default)]
    pub(super) struct MemoryStore(
        std::sync::Mutex<Option<String>>,
        std::sync::atomic::AtomicBool,
        /// Set once the session is removed.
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
            self.2.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    fn allowance(plan: &str, status: &str, left: u32) -> serde_json::Value {
        serde_json::json!({
            "plan": plan, "status": status,
            "period": { "start": "2026-12-01T00:00:00Z", "end": "2099-01-01T00:00:00Z" },
            "limits": { "transcribe_seconds": 108000 }, "used": {},
            "remaining": { "transcribe_seconds": left }, "asOf": "2026-12-06T00:00:00Z"
        })
    }

    pub(super) async fn platform(server: &MockServer, store: Arc<MemoryStore>) -> Arc<Platform> {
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

    #[tokio::test]
    async fn account_deletion_opens_on_the_issuer() {
        let server = MockServer::start().await;
        let platform = platform(&server, Arc::default()).await;
        assert_eq!(
            platform.delete_account_url().unwrap().as_str(),
            format!("{}/account/delete", server.uri())
        );
    }

    #[test]
    fn staging_and_stable_builds_ignore_address_variables() {
        let env = |_: &str| Some("https://elsewhere.example".to_owned());
        let issuer = |compiled| {
            Config::from_sources(None, compiled, env).map(|config| config.issuer.to_string())
        };
        let elsewhere = Some("https://elsewhere.example/".to_owned());
        assert_eq!(issuer(None), elsewhere);
        assert_eq!(issuer(Some(Channel::Nightly)), elsewhere);
        assert_ne!(issuer(Some(Channel::Staging)), elsewhere);
        assert_ne!(issuer(Some(Channel::Stable)), elsewhere);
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
                ResponseTemplate::new(200).set_body_json(allowance("trial", "trialing", 108000)),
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
    async fn a_plan_that_never_loaded_fails_instead_of_reading_as_spent() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let platform = platform(&server, store).await;
        assert!(platform.provider_access().await.is_err());
        assert!(platform.account().claims.is_none());
    }

    #[tokio::test]
    async fn a_failed_plan_check_is_tried_again_at_once() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        let down = Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(ResponseTemplate::new(503))
            .mount_as_scoped(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let platform = platform(&server, store).await;
        let window = Duration::from_secs(300);
        assert!(platform.refresh_if_older(window).await.is_err());
        drop(down);
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("light", "active", 3_600)),
            )
            .mount(&server)
            .await;
        platform.refresh_if_older(window).await.unwrap();
        assert!(platform.account().claims.is_some());
    }

    #[tokio::test]
    async fn a_silent_connection_does_not_hold_up_the_sign_in_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _silent = tokio::net::TcpStream::connect(address).await.unwrap();
        let back = format!("http://{address}/callback?code=the-code&state=s");
        tokio::spawn(async move { reqwest::get(back).await });
        let code = tokio::time::timeout(Duration::from_secs(10), wait_for_code(&listener, "s"))
            .await
            .expect("the silent connection stalled the callback")
            .unwrap();
        assert_eq!(code, "the-code");
    }

    #[tokio::test]
    async fn a_second_sign_in_reopens_the_waiting_page_without_waiting_for_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 600
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("light", "active", 3_600)),
            )
            .mount(&server)
            .await;
        let platform = platform(&server, Arc::new(MemoryStore::default())).await;
        let param = |url: &Url, name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };

        // The first tab is closed before the person finishes.
        let (first_url, opened) = tokio::sync::oneshot::channel();
        let first = tokio::spawn({
            let platform = platform.clone();
            async move {
                platform
                    .sign_in(Some("google"), |url| async move {
                        let _ = first_url.send(url);
                        Ok(())
                    })
                    .await
            }
        });
        let first_url = opened.await.unwrap();
        assert_eq!(param(&first_url, "provider").as_deref(), Some("google"));

        // Clicking again, several times, opens the same sign-in, here with another provider, and
        // each click returns at once instead of holding a service slot until the first finishes.
        let mut reopened = None;
        for _ in 0..5 {
            let (url_sent, url_opened) = tokio::sync::oneshot::channel();
            tokio::time::timeout(
                Duration::from_secs(2),
                platform.sign_in(Some("github"), |url| async move {
                    let _ = url_sent.send(url);
                    Ok(())
                }),
            )
            .await
            .expect("a second click waited for the first sign-in")
            .unwrap();
            reopened = Some(url_opened.await.unwrap());
        }
        let url = reopened.unwrap();
        assert_eq!(param(&url, "state"), param(&first_url, "state"));
        assert_eq!(param(&url, "provider").as_deref(), Some("github"));
        assert!(!first.is_finished());

        // The browser finishes it, and the first sign-in completes.
        let back = format!(
            "{}?code=the-code&state={}",
            param(&url, "redirect_uri").unwrap(),
            param(&url, "state").unwrap()
        );
        reqwest::get(back).await.unwrap();
        first.await.unwrap().unwrap();
        assert_eq!(platform.account().user.unwrap().id.as_ref(), "usr_1");
        assert!(platform.sign_in_page().is_none());
    }

    #[tokio::test]
    async fn the_account_and_its_allowance_load_together() {
        let server = MockServer::start().await;
        let slow = Duration::from_millis(200);
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "id": "usr_1" }))
                    .set_delay(slow),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(allowance("light", "active", 0))
                    .set_delay(slow),
            )
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let platform = platform(&server, store).await;
        let started = Instant::now();
        platform.refresh_account().await.unwrap();
        let took = started.elapsed();
        eprintln!("account load took {took:?}");
        assert!(took < slow * 2, "the reads ran one after another: {took:?}");
        assert_eq!(platform.account().user.unwrap().id.as_ref(), "usr_1");
    }

    #[tokio::test]
    async fn refusals_without_an_allowance_keep_the_plan_and_say_busy_or_sign_in() {
        use crate::product::account::UNAVAILABLE;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        let light = Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("light", "active", 54_000)),
            )
            .mount_as_scoped(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "refresh_token": "r", "expires_at": u64::MAX / 2 })
                .to_string(),
        );
        let platform = platform(&server, store).await;
        platform.refresh_account().await.unwrap();
        let before = platform.account();
        drop(light);
        let refused = |reason: &str| {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "ok": false, "reason": reason }))
        };
        let keeps_the_plan = |platform: &Platform| {
            // Never 0 hours or out of hours: the plan stays as it was.
            assert_eq!(platform.account(), before);
            assert!(
                platform
                    .account()
                    .has(crate::product::account::TRANSCRIPTION)
            );
        };
        // As the contract fixture sends them: no allowance at all.
        let busy = Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(refused("rate_limited"))
            .mount_as_scoped(&server)
            .await;
        let error = platform.refresh_account().await.unwrap_err();
        assert_eq!(error.to_string(), UNAVAILABLE);
        keeps_the_plan(&platform);
        drop(busy);
        // Signed out for a stale token: renewed once, like a 401, and the read goes through.
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "access_token": "new", "expires_in": 600 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .and(header("authorization", "Bearer a"))
            .respond_with(refused("signed_out"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .and(header("authorization", "Bearer new"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("light", "active", 54_000)),
            )
            .mount(&server)
            .await;
        platform.refresh_account().await.unwrap();
        keeps_the_plan(&platform);
        // Still signed out after the renewal: then it says so.
        let _out = Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(refused("signed_out"))
            .with_priority(1)
            .mount_as_scoped(&server)
            .await;
        let error = platform.refresh_account().await.unwrap_err();
        assert_eq!(error.to_string(), "Sign in again to continue.");
        keeps_the_plan(&platform);
    }

    #[tokio::test]
    async fn a_plan_bought_elsewhere_reaches_the_app_before_a_refusal() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        let spent = Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(allowance("light", "active", 0)))
            .mount_as_scoped(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let platform = platform(&server, store).await;
        platform.refresh_account().await.unwrap();
        assert!(!platform.provider_access().await.unwrap().speech);
        drop(spent);
        // Bought on the website meanwhile, and a minute has passed since the last look.
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("medium", "active", 126_000)),
            )
            .mount(&server)
            .await;
        *platform.checked_at.lock().unwrap() = None;
        assert!(platform.provider_access().await.unwrap().speech);
    }

    #[tokio::test]
    async fn the_trial_starts_only_while_available_and_a_refused_start_offers_checkout() {
        use crate::product::account::Offer;
        // (trialAvailable, what startTrial returns, starts asked for, the offer after)
        let cases = [
            (Some(true), allowance("trial", "trialing", 108000), 1, None),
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

    #[test]
    fn the_trial_key_is_a_salted_sha256_of_the_machine_id() {
        let key = trial_device("RAW-MAC-UUID-1234").unwrap();
        // printf 'takeaway-trial-v1:RAW-MAC-UUID-1234' | shasum -a 256
        assert_eq!(
            key,
            "1ca4cad86462328ddb82a4ee48fba4a2ca7d29c53770f23069be8a28c21313c1" // gitleaks:allow
        );
        assert!(key.len() == 64 && key.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        assert_eq!(trial_device(" \n"), None);
    }

    #[tokio::test]
    async fn the_trial_start_sends_the_macs_key_never_its_id_and_reads_the_tier() {
        const RAW: &str = "RAW-MAC-UUID-1234";
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        let mut none = allowance("none", "none", 0);
        none["trialAvailable"] = true.into();
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(none))
            .mount(&server)
            .await;
        let grow = format!(
            "{}/account/work-email?app=takeaway&from=platform",
            server.uri()
        );
        let mut small = allowance("trial", "trialing", 18000);
        small["trial"] = serde_json::json!({ "tier": "small", "growUrl": grow });
        Mock::given(method("POST"))
            .and(path("/trial"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "device": trial_device(RAW).unwrap()
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(small))
            .expect(1)
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let mut platform = platform(&server, store).await;
        Arc::get_mut(&mut platform).unwrap().machine_uid = || Some(RAW.into());
        platform.refresh_account().await.unwrap();
        for request in server.received_requests().await.unwrap() {
            let seen = format!(
                "{} {:?} {}",
                request.url,
                request.headers,
                String::from_utf8_lossy(&request.body)
            );
            assert!(!seen.contains(RAW), "{seen}");
        }
        let claims = platform.account().claims.unwrap();
        assert!(claims.small_trial() && claims.trial());
        assert_eq!(platform.grow_url().unwrap().as_str(), grow);
    }

    #[tokio::test]
    async fn after_checkout_a_return_reads_the_plan_until_it_changes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        let trial = Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("trial", "trialing", 108_000)),
            )
            .mount_as_scoped(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let platform = platform(&server, store).await;
        platform.refresh_account().await.unwrap();
        let reads = || async { server.received_requests().await.unwrap().len() };
        let within = Duration::from_secs(300);
        platform.checkout_opened();
        // The quick watch reads it unchanged and gives up before the payment lands.
        platform.refresh_account().await.unwrap();
        let before = reads().await;
        platform.refresh_if_older(within).await.unwrap();
        assert!(
            reads().await > before,
            "a return after the watch still reads"
        );
        drop(trial);
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("light", "active", 54_000)),
            )
            .mount(&server)
            .await;
        platform.refresh_if_older(within).await.unwrap();
        assert_eq!(platform.account().claims.unwrap().plan, "light");
        let paid = reads().await;
        platform.refresh_if_older(within).await.unwrap();
        assert_eq!(
            reads().await,
            paid,
            "once the plan changed, a fresh plan isn't read"
        );
    }

    #[tokio::test]
    async fn checkout_opened_before_the_plan_loaded_keeps_reading_on_return() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(allowance("trial", "trialing", 108_000)),
            )
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let platform = platform(&server, store).await;
        // No plan loaded yet when checkout opens.
        platform.checkout_opened();
        platform.refresh_account().await.unwrap();
        let reads = || async { server.received_requests().await.unwrap().len() };
        let before = reads().await;
        platform
            .refresh_if_older(Duration::from_secs(300))
            .await
            .unwrap();
        assert!(
            reads().await > before,
            "the first plan read is the baseline, not a change"
        );
    }

    #[tokio::test]
    async fn the_grow_page_stays_on_the_sign_in_site_and_reads_the_plan_on_return() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "usr_1" })),
            )
            .mount(&server)
            .await;
        let mut small = allowance("trial", "trialing", 18000);
        small["trial"] =
            serde_json::json!({ "tier": "small", "growUrl": "https://elsewhere.example/grow" });
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(small))
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a", "expires_at": u64::MAX / 2 }).to_string(),
        );
        let platform = platform(&server, store).await;
        platform.refresh_account().await.unwrap();
        assert_eq!(
            platform.grow_url().unwrap().as_str(),
            format!("{}/account/work-email?app=takeaway", server.uri())
        );
        let reads = || async { server.received_requests().await.unwrap().len() };
        let before = reads().await;
        platform
            .refresh_if_older(Duration::from_secs(300))
            .await
            .unwrap();
        assert_eq!(reads().await, before, "a fresh plan isn't read again");
        platform.recheck_on_return();
        platform
            .refresh_if_older(Duration::from_secs(300))
            .await
            .unwrap();
        let after_first = reads().await;
        assert!(
            after_first > before,
            "after the grow page, coming back reads it"
        );
        // Back once before the emailed link was tapped: the next return still reads.
        platform
            .refresh_if_older(Duration::from_secs(300))
            .await
            .unwrap();
        let after_second = reads().await;
        assert!(
            after_second > after_first,
            "a later return reads it while the trial is small"
        );
        let mut grown = allowance("trial", "trialing", 108_000);
        grown["trial"] = serde_json::json!({ "tier": "full" });
        Mock::given(method("GET"))
            .and(path("/allowance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(grown))
            .with_priority(1)
            .mount(&server)
            .await;
        platform
            .refresh_if_older(Duration::from_secs(300))
            .await
            .unwrap();
        assert!(!platform.account().claims.unwrap().small_trial());
        let grown_reads = reads().await;
        platform
            .refresh_if_older(Duration::from_secs(300))
            .await
            .unwrap();
        assert_eq!(
            reads().await,
            grown_reads,
            "once grown, rechecks are occasional again"
        );
    }

    #[tokio::test]
    async fn signed_out_means_no_stored_sign_in() {
        let server = MockServer::start().await;
        assert!(
            platform(&server, Arc::new(MemoryStore::default()))
                .await
                .signed_out()
        );
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
                .to_string(),
        );
        assert!(!platform(&server, store).await.signed_out());
    }

    struct Unreadable;

    impl SecureStore for Unreadable {
        fn read(&self, _: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
            Box::pin(async { Err(failure("locked")) })
        }
        fn write(&self, _: String, _: Zeroizing<String>) -> BoxFuture<'static, Result<()>> {
            Box::pin(async { Err(failure("locked")) })
        }
        fn remove(&self, _: String) -> BoxFuture<'static, Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// A Keychain that can't be read at first (locked, access not yet allowed), then can.
    struct LockedAtFirst(
        std::sync::atomic::AtomicBool,
        String,
        /// Reads that could have put up a dialog: only the one at launch.
        std::sync::atomic::AtomicU32,
    );

    impl SecureStore for LockedAtFirst {
        // The read a person's action would make could ask, and would get the session; the
        // renewal must never use it.
        fn read(&self, _: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
            let asked = self.2.fetch_add(1, Ordering::SeqCst);
            let value = (asked > 0 || !self.0.load(Ordering::SeqCst))
                .then(|| Zeroizing::new(self.1.clone()));
            Box::pin(async move { value.map(Some).ok_or_else(|| failure("locked")) })
        }
        fn read_quietly(&self, _: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
            let value = (!self.0.load(Ordering::SeqCst)).then(|| Zeroizing::new(self.1.clone()));
            Box::pin(async move { value.map(Some).ok_or_else(|| failure("locked")) })
        }
        fn write(&self, _: String, _: Zeroizing<String>) -> BoxFuture<'static, Result<()>> {
            Box::pin(async { Ok(()) })
        }
        fn remove(&self, _: String) -> BoxFuture<'static, Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// O63: a sign-in the Keychain holds but won't hand over yet is busy, not a sign-out, and
    /// the next renewal asks the Keychain again: once it can be read, the session goes on.
    #[tokio::test]
    async fn a_locked_keychain_at_launch_waits_and_a_later_read_goes_through() {
        let server = MockServer::start().await;
        let saved = serde_json::json!({ "access_token": "kept", "refresh_token": "refresh-1", "expires_at": now() + 3600 })
            .to_string();
        let store = Arc::new(LockedAtFirst(
            std::sync::atomic::AtomicBool::new(true),
            saved,
            Default::default(),
        ));
        let config = Config::new(&server.uri(), &server.uri(), None).unwrap();
        let platform = Platform::new(config, store.clone()).await;
        assert!(platform.account().stored_sign_in);
        assert!(matches!(
            platform.access_token().await,
            Err(ServiceError::Busy)
        ));
        // Asked again, not cached as missing.
        assert!(matches!(
            platform.access_token().await,
            Err(ServiceError::Busy)
        ));
        // No renewal used a read that could ask: only launch did.
        assert_eq!(store.2.load(Ordering::SeqCst), 1);
        store.0.store(false, Ordering::SeqCst);
        assert_eq!(platform.access_token().await.unwrap(), "kept");
        assert_eq!(store.2.load(Ordering::SeqCst), 1);
    }

    /// Offline, or with the platform down, an expired access token keeps the sign-in: the app
    /// stays open on it. So does a Keychain it can't read. Only a refused refresh or signing out
    /// ends it.
    #[tokio::test]
    async fn a_kept_sign_in_survives_an_unreachable_or_failing_server() {
        let expired = serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
            .to_string();
        let fresh = MockServer::start().await;
        let none = platform(&fresh, Arc::new(MemoryStore::default())).await;
        assert!(!none.account().stored_sign_in);
        none.refresh_account().await.unwrap();
        assert!(!none.account().stored_sign_in);
        let config = Config::new(&fresh.uri(), &fresh.uri(), None).unwrap();
        let locked = Platform::new(config, Arc::new(Unreadable)).await;
        locked.refresh_account().await.unwrap();
        assert!(locked.account().stored_sign_in);

        // Not pooled: a pooled server outlives the drop and may answer for another test.
        let offline = MockServer::builder().start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(expired.clone());
        let platform_offline = platform(&offline, store.clone()).await;
        drop(offline);
        assert!(platform_offline.access_token().await.is_err());
        assert!(platform_offline.refresh_account().await.is_err());
        assert!(platform_offline.account().stored_sign_in);
        assert!(store.0.lock().unwrap().is_some());

        let down = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&down)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(expired);
        let platform_down = platform(&down, store.clone()).await;
        assert!(platform_down.access_token().await.is_err());
        assert!(platform_down.account().stored_sign_in);
        assert!(store.0.lock().unwrap().is_some());
    }

    #[tokio::test]
    async fn twenty_callers_at_expiry_share_one_refresh() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
                .to_string(),
        );
        // Platform ends the session if a replaced refresh token is used again: one refresh only.
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({
                        "access_token": "new", "refresh_token": "refresh-2", "expires_in": 600
                    }))
                    .set_delay(std::time::Duration::from_millis(100)),
            )
            .expect(1)
            .mount(&server)
            .await;
        let platform = Arc::new(platform(&server, store.clone()).await);
        let callers = (0..20).map(|_| {
            let platform = platform.clone();
            tokio::spawn(async move { platform.access_token().await })
        });
        for caller in futures::future::join_all(callers).await {
            assert_eq!(caller.unwrap().unwrap(), "new");
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn a_token_the_server_refused_is_renewed_even_while_in_date() {
        // Review 12-20: a key-list stall or clock skew makes the hosted server refuse a token
        // that is still good here. Handing the cached one back would read as a sign-out.
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        let later = now() + 3600;
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "cached", "refresh_token": "refresh-1", "expires_at": later })
                .to_string(),
        );
        let refresh = Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "renewed", "refresh_token": "refresh-2", "expires_in": 600
            })))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        assert_eq!(platform.access_token().await.unwrap(), "cached");
        // The account may not load here; the renewal happens first either way.
        let _ = platform.provider_access_refusing(Some("cached")).await;
        assert_eq!(platform.access_token().await.unwrap(), "renewed");
        drop(refresh);
        // A renewal the platform refuses is a real sign-out.
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({ "error": "invalid_grant" })),
            )
            .mount(&server)
            .await;
        assert!(
            platform
                .provider_access_refusing(Some("renewed"))
                .await
                .is_err()
        );
        assert!(!platform.account().signed_in());
        // Not the person's doing, so a recording in progress goes on.
        assert!(platform.session_refused());
        platform.sign_out().await.unwrap();
        assert!(!platform.session_refused());
    }

    /// A refresh the account refuses while another process keeps rotating the session: each read
    /// of the store finds a newer one than the last.
    struct RotatingStore(Arc<MemoryStore>, std::sync::atomic::AtomicU32);

    impl wiremock::Respond for RotatingStore {
        fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
            let n = self.1.fetch_add(1, Ordering::SeqCst);
            *self.0.0.lock().unwrap() = Some(
                serde_json::json!({ "access_token": format!("other-{n}"), "refresh_token": format!("rotated-{n}"), "expires_at": 1 })
                    .to_string(),
            );
            ResponseTemplate::new(400)
                .set_body_json(serde_json::json!({ "error": "invalid_grant" }))
        }
    }

    /// Review 12-20: only the account refusing the session signs anyone out. Each path that
    /// answers "Sign in…" without that keeps the session, and the hosted run waits.
    #[tokio::test]
    async fn only_a_refused_session_is_typed_signed_out() {
        use speech_client::Renewal;
        let session = |access: &str, expires_at: u64| {
            serde_json::json!({ "access_token": access, "refresh_token": "refresh-1", "expires_at": expires_at })
                .to_string()
        };
        let kept = |platform: &Platform, store: &MemoryStore| {
            assert!(platform.account().stored_sign_in, "the sign-in is kept");
            assert!(
                !store.2.load(Ordering::SeqCst),
                "the store is never cleared"
            );
        };

        // 1. Offline at launch, then a key-list stall: the token renews, but the account load
        // just after gets 401 twice (api_with's "Sign in again").
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(session("cached", now() + 3600));
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "renewed", "refresh_token": "refresh-2", "expires_in": 600
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let stalled = platform(&server, store.clone()).await;
        let error = stalled
            .provider_access_refusing(Some("cached"))
            .await
            .err()
            .expect("the account load was refused");
        assert!(!matches!(error, ServiceError::SignedOut(_)), "{error}");
        assert_eq!(
            crate::meeting::hosted::renewal(Err(error)),
            Renewal::Unavailable
        );
        kept(&stalled, &store);

        // 2. A refused refresh, then a store that can't be read: unconfirmed, not a sign-out.
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(session("old", 1));
        let unreadable = platform(&server, store.clone()).await;
        *store.0.lock().unwrap() = Some("not json".into());
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({ "error": "invalid_grant" })),
            )
            .mount(&server)
            .await;
        let error = unreadable.access_token().await.unwrap_err();
        assert!(!matches!(error, ServiceError::SignedOut(_)), "{error}");
        assert_eq!(
            crate::meeting::hosted::renewal(Err(error)),
            Renewal::Unavailable
        );
        kept(&unreadable, &store);

        // 3. Another process rotated the session again after we took up its first rotation.
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(session("old", 1));
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(RotatingStore(store.clone(), Default::default()))
            .mount(&server)
            .await;
        let rotated = platform(&server, store.clone()).await;
        let error = rotated.access_token().await.unwrap_err();
        assert!(!matches!(error, ServiceError::SignedOut(_)), "{error}");
        assert_eq!(
            crate::meeting::hosted::renewal(Err(error)),
            Renewal::Unavailable
        );
        kept(&rotated, &store);

        // The one sign-out: the account refuses the refresh and the store still holds it.
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(session("old", 1));
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({ "error": "invalid_grant" })),
            )
            .mount(&server)
            .await;
        let refused = platform(&server, store.clone()).await;
        let error = refused.access_token().await.unwrap_err();
        assert!(matches!(error, ServiceError::SignedOut(_)), "{error}");
        assert_eq!(
            crate::meeting::hosted::renewal(Err(error)),
            Renewal::SignedOut
        );
        assert!(
            store.2.load(Ordering::SeqCst),
            "the refused session is forgotten"
        );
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
        assert!(platform.account().stored_sign_in);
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
        assert!(!platform.account().stored_sign_in);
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

    /// Platform's rule: every refresh rotates the token, and only the current one or the one
    /// just used to get it is accepted. Tokens are `r<n>` with access token `a<n>`.
    struct Rotating {
        /// (current, previous)
        tokens: std::sync::Mutex<(u32, u32)>,
        expires_in: std::sync::atomic::AtomicU64,
    }

    impl Rotating {
        async fn mount(server: &MockServer) -> Arc<Self> {
            let rotating = Arc::new(Self {
                tokens: std::sync::Mutex::new((1, 0)),
                expires_in: 0.into(),
            });
            let state = rotating.clone();
            Mock::given(method("POST"))
                .and(path("/oauth/token"))
                .respond_with(move |request: &wiremock::Request| state.answer(request))
                .mount(server)
                .await;
            rotating
        }

        fn answer(&self, request: &wiremock::Request) -> ResponseTemplate {
            let body = String::from_utf8_lossy(&request.body);
            let mut tokens = self.tokens.lock().unwrap();
            let (current, previous) = *tokens;
            let Some(used) = [current, previous]
                .into_iter()
                .find(|n| body.contains(&format!("refresh_token=r{n}&")))
            else {
                return ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({ "error": "invalid_grant" }));
            };
            let next = current + 1;
            *tokens = (next, used);
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(20))
                .set_body_json(serde_json::json!({
                    "access_token": format!("a{next}"),
                    "refresh_token": format!("r{next}"),
                    "expires_in": self.expires_in.load(Ordering::SeqCst),
                }))
        }

        fn current(&self) -> Option<String> {
            Some(format!("r{}", self.tokens.lock().unwrap().0))
        }
    }

    fn expired_session(store: &MemoryStore, n: u32) {
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": format!("a{n}"), "refresh_token": format!("r{n}"), "expires_at": 1 })
                .to_string(),
        );
    }

    /// Two processes of one channel: their own `Platform`s over the same store and lock file.
    async fn two_processes(
        server: &MockServer,
        store: &Arc<MemoryStore>,
        lock: &std::path::Path,
    ) -> (Arc<Platform>, Arc<Platform>) {
        let process = || async {
            let mut config = Config::new(&server.uri(), &server.uri(), None).unwrap();
            config.session_lock = Some(lock.join("platform-session.lock"));
            Platform::new(config, store.clone()).await
        };
        (process().await, process().await)
    }

    async fn held(platform: &Platform) -> Option<String> {
        platform
            .tokens
            .lock()
            .await
            .as_ref()
            .and_then(|tokens| tokens.refresh_token.clone())
    }

    #[tokio::test]
    async fn two_processes_refreshing_together_both_keep_the_session() {
        let server = MockServer::start().await;
        let rotating = Rotating::mount(&server).await;
        let store = Arc::new(MemoryStore::default());
        expired_session(&store, 1);
        let lock = tempfile::tempdir().unwrap();
        let (old, new) = two_processes(&server, &store, lock.path()).await;
        // Tokens that expire at once: every call refreshes.
        let refreshes = |platform: Arc<Platform>| async move {
            for _ in 0..4 {
                platform.access_token().await.unwrap();
            }
        };
        tokio::join!(refreshes(old.clone()), refreshes(new.clone()));
        assert!(
            !store.2.load(Ordering::SeqCst),
            "the store was never emptied"
        );

        rotating.expires_in.store(600, Ordering::SeqCst);
        let token = old.access_token().await.unwrap();
        assert_eq!(
            new.access_token().await.unwrap(),
            token,
            "taken up, not refreshed"
        );
        assert_eq!(held(&old).await, rotating.current());
        assert_eq!(held(&new).await, rotating.current());
        assert!(store.0.lock().unwrap().as_deref().unwrap().contains(&token));
    }

    #[tokio::test]
    async fn a_process_that_refreshed_and_quit_leaves_the_session_for_the_others() {
        let server = MockServer::start().await;
        let rotating = Rotating::mount(&server).await;
        let store = Arc::new(MemoryStore::default());
        expired_session(&store, 1);
        let lock = tempfile::tempdir().unwrap();
        let (quitting, staying) = two_processes(&server, &store, lock.path()).await;
        // Two refreshes put r1 out of reach, then the process is gone.
        quitting.access_token().await.unwrap();
        quitting.access_token().await.unwrap();
        drop(quitting);
        assert_eq!(staying.access_token().await.unwrap(), "a4");
        assert_eq!(held(&staying).await, rotating.current());
        assert!(!store.2.load(Ordering::SeqCst));
        assert!(staying.account().stored_sign_in);
    }

    #[tokio::test]
    async fn a_refresh_never_runs_without_the_session_lock() {
        let server = MockServer::start().await;
        let rotating = Rotating::mount(&server).await;
        let store = Arc::new(MemoryStore::default());
        expired_session(&store, 1);
        let lock = tempfile::tempdir().unwrap();
        let (waiting, _) = two_processes(&server, &store, lock.path()).await;
        // Another process holds the lock past the wait.
        let holder = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock.path().join("platform-session.lock"))
            .unwrap();
        holder.try_lock().unwrap();
        let error = waiting.access_token().await.unwrap_err().to_string();
        assert!(!error.starts_with("Sign in"), "{error}");
        assert_eq!(rotating.current(), Some("r1".into()), "r1 was never spent");
        // Once the lock is free, the refresh goes ahead.
        drop(holder);
        waiting.access_token().await.unwrap();
        assert_ne!(rotating.current(), Some("r1".into()));
    }

    #[tokio::test]
    async fn a_dead_token_saved_without_the_lock_falls_back_to_the_one_this_process_got() {
        let server = MockServer::start().await;
        let rotating = Rotating::mount(&server).await;
        let store = Arc::new(MemoryStore::default());
        expired_session(&store, 1);
        let lock = tempfile::tempdir().unwrap();
        let (_, new) = two_processes(&server, &store, lock.path()).await;
        // An old build without the lock spends r1 and gets r2.
        let old = reqwest::Client::new()
            .post(format!("{}/oauth/token", server.uri()))
            .body("grant_type=refresh_token&refresh_token=r1&")
            .send()
            .await
            .unwrap();
        assert!(old.status().is_success());
        // This process spends r1 too, gets r3, and r2 is now dead.
        assert_eq!(new.access_token().await.unwrap(), "a3");
        // The old build saves its dead r2 over r3 and quits.
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "a2", "refresh_token": "r2", "expires_at": 1 })
                .to_string(),
        );
        assert_eq!(new.access_token().await.unwrap(), "a4");
        assert_eq!(held(&new).await, rotating.current());
        assert!(!store.2.load(Ordering::SeqCst));
        assert!(store.0.lock().unwrap().as_deref().unwrap().contains("r4"));
    }

    #[tokio::test]
    async fn a_corrupt_stored_session_after_a_refusal_is_kept() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        expired_session(&store, 1);
        let elsewhere = store.clone();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(move |_: &wiremock::Request| {
                *elsewhere.0.lock().unwrap() = Some("{\"access_token\":".into());
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({ "error": "invalid_grant" }))
            })
            .mount(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        assert!(platform.access_token().await.is_err());
        assert!(!store.2.load(Ordering::SeqCst));
        assert!(platform.account().stored_sign_in);
    }

    #[tokio::test]
    async fn a_refused_refresh_takes_up_a_newer_stored_session() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        expired_session(&store, 1);
        // A process without the lock spends r1 and saves r2 while this one asks.
        let elsewhere = store.clone();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(move |_: &wiremock::Request| {
                *elsewhere.0.lock().unwrap() = Some(
                    serde_json::json!({ "access_token": "a2", "refresh_token": "r2", "expires_at": now() + 600 })
                        .to_string(),
                );
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({ "error": "invalid_grant" }))
            })
            .expect(1)
            .mount(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        assert_eq!(platform.access_token().await.unwrap(), "a2");
        assert_eq!(held(&platform).await.as_deref(), Some("r2"));
        assert!(!store.2.load(Ordering::SeqCst));
        assert!(platform.account().stored_sign_in);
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
        // Google calendars switched off in this environment: the button hides.
        let off = Mock::given(method("POST"))
            .and(path("/google/calendar-token"))
            .respond_with(ResponseTemplate::new(404))
            .mount_as_scoped(&server)
            .await;
        assert_eq!(
            platform.google_calendar().await.unwrap(),
            GoogleCalendar::Unavailable
        );
        drop(off);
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
    async fn a_refused_refresh_during_a_calendar_token_signs_out_instead_of_hanging() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "old", "refresh_token": "refresh-1", "expires_at": 1 })
                .to_string(),
        );
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
        let platform = platform(&server, store.clone()).await;
        let calendar = tokio::time::timeout(Duration::from_secs(5), platform.google_calendar())
            .await
            .expect("the calendar token must not wait on itself");
        assert_eq!(calendar.unwrap(), GoogleCalendar::SignIn);
        // Every hosted request, recording start included, waits on this lock.
        tokio::time::timeout(Duration::from_secs(5), platform.access_token())
            .await
            .expect("the refresh lock is released")
            .unwrap_err();
        assert!(
            store.0.lock().unwrap().is_none(),
            "the sign-in is forgotten"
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
        assert!(platform.account().stored_sign_in);
        platform.sign_out().await.unwrap();
        assert!(store.0.lock().unwrap().is_none());
        assert!(!platform.account().stored_sign_in);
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

    /// Platform's live staging trial matrix, 13 Dec: each real allowance through the parser to
    /// the account step and the trial dialog. A refused trial reports the calendar month with
    /// nothing left, so only its tier may decide the screen.
    #[test]
    fn each_staging_trial_payload_picks_its_screen() {
        use crate::product::account::NoTrial;
        use crate::product::onboarding::TrialPhase;
        use crate::product::trial::Dialog;
        // 2026-12-13T17:00:00Z, just after the matrix ran.
        let now = 1_797_181_200;
        let me = Me {
            id: "user".into(),
            email: None,
        };
        let cases = [
            (
                "own domain",
                r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:22:56.174Z","end":"2026-12-27T16:22:56.174Z"},"limits":{"transcribe_seconds":108000,"ai_tokens":1000000},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":108000,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"full"}}"#,
                TrialPhase::Started { days: Some(14) },
                Some(Dialog::Started { days: 14 }),
            ),
            (
                ".edu",
                r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:23:01.691Z","end":"2026-12-27T16:23:01.691Z"},"limits":{"transcribe_seconds":108000,"ai_tokens":1000000},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":108000,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"full"}}"#,
                TrialPhase::Started { days: Some(14) },
                Some(Dialog::Started { days: 14 }),
            ),
            (
                "gmail",
                r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:23:07.674Z","end":"2026-12-27T16:23:07.674Z"},"limits":{"transcribe_seconds":18000,"ai_tokens":1000000},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":18000,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"small","growUrl":"https://account.example.com/account/work-email?app=takeaway"}}"#,
                TrialPhase::Small,
                Some(Dialog::Small),
            ),
            (
                "same gmail, new Mac",
                r#"{"plan":"none","status":"none","period":{"start":"2026-12-01T00:00:00.000Z","end":"2027-01-01T00:00:00.000Z"},"limits":{"transcribe_seconds":0,"ai_tokens":0},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":0,"ai_tokens":0},"trialAvailable":false,"trial":{"tier":"none","why":"used"}}"#,
                TrialPhase::NoTrial(NoTrial::Used),
                Some(Dialog::NoTrial(NoTrial::Used)),
            ),
            (
                "Apple relay",
                r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:23:18.050Z","end":"2026-12-27T16:23:18.050Z"},"limits":{"transcribe_seconds":18000,"ai_tokens":1000000},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":18000,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"small","growUrl":"https://account.example.com/account/work-email?app=takeaway"}}"#,
                TrialPhase::Small,
                Some(Dialog::Small),
            ),
            (
                "mailinator",
                r#"{"plan":"none","status":"none","period":{"start":"2026-12-01T00:00:00.000Z","end":"2027-01-01T00:00:00.000Z"},"limits":{"transcribe_seconds":0,"ai_tokens":0},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":0,"ai_tokens":0},"trialAvailable":false,"trial":{"tier":"none","why":"disposable"}}"#,
                TrialPhase::NoTrial(NoTrial::Disposable),
                Some(Dialog::NoTrial(NoTrial::Disposable)),
            ),
            (
                "second account, used Mac",
                r#"{"plan":"none","status":"none","period":{"start":"2026-12-01T00:00:00.000Z","end":"2027-01-01T00:00:00.000Z"},"limits":{"transcribe_seconds":0,"ai_tokens":0},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":0,"ai_tokens":0},"trialAvailable":false,"trial":{"tier":"none","why":"used"}}"#,
                TrialPhase::NoTrial(NoTrial::Used),
                Some(Dialog::NoTrial(NoTrial::Used)),
            ),
            (
                "small grown to full",
                r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:23:07.674Z","end":"2026-12-27T16:23:07.674Z"},"limits":{"transcribe_seconds":108000,"ai_tokens":1000000},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":108000,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"full"}}"#,
                TrialPhase::Started { days: Some(14) },
                Some(Dialog::Started { days: 14 }),
            ),
        ];
        for (name, json, phase, dialog) in cases {
            let allowance: Allowance = serde_json::from_str(json).unwrap();
            let account = account_from(&me, &allowance);
            assert_eq!(TrialPhase::of(&account, now), phase, "{name}");
            let shown = crate::product::trial::next(&account, now, &Default::default());
            assert_eq!(shown.map(|(dialog, _)| dialog), dialog, "{name}");
        }
    }

    #[tokio::test]
    async fn problem_report_preview_matches_what_is_sent() {
        let server = MockServer::start().await;
        let logs = "WARN audio::capture device changed, retrying\nERROR transcribe::hosted service busy (503)".to_owned();
        let preview = crate::telemetry::problem_report_from(
            "It stopped after I pressed Stop",
            Some(logs.clone()),
            Some("Takeaway 1.0 · macOS 15.4".into()),
        );
        assert_eq!(preview.logs.as_deref(), Some(logs.as_str()));
        Mock::given(method("POST"))
            .and(path("/report"))
            .and(header("authorization", "Bearer report-token"))
            .and(wiremock::matchers::body_json(
                serde_json::to_value(&preview).unwrap(),
            ))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(serde_json::json!({ "id": "report-1" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let store = Arc::new(MemoryStore::default());
        *store.0.lock().unwrap() = Some(
            serde_json::json!({ "access_token": "report-token", "expires_at": u64::MAX / 2 })
                .to_string(),
        );
        let platform = platform(&server, store).await;
        platform.file_report(&preview).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let sent: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(sent, serde_json::to_value(&preview).unwrap());
    }
}
