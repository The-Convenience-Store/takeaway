//! Sign-in: OAuth 2.1 authorization code with PKCE, as in the Mac app's `product/platform.rs`. The
//! app shows the page, makes the requests and keeps what `Answer::save` holds in the phone's secure storage, so
//! nothing secret is ever in a file. One process holds the session, so the Mac's locks between
//! processes aren't needed here.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::{Url, form_urlencoded};

/// The token audience of Takeaway's API.
const AUDIENCE: &str = "https://takeaway.theconveniencestore.ai";
const SCOPE: &str = "takeaway:read takeaway:write takeaway:record offline_access";
/// Asked for only with Google, on its own screen. Anyone else would get an extra page for it.
const CALENDAR_SCOPE: &str = "google.calendar:read";
/// Refresh this long before the access token runs out.
const REFRESH_EARLY_SECONDS: u64 = 60;

/// A form to post to `url`, then to pass to [`Account::answered`] with its `id`.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub url: String,
    pub form: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Token {
    Ready(String),
    /// Make this request first, then ask again.
    Refresh(Request),
    /// A refresh is under way: ask again after its answer.
    Wait,
    SignedOut,
}

/// What is known of the signed-in person. The id outlives an ended session, so what is
/// recorded until they are back still belongs to them.
#[derive(Clone)]
struct Session {
    account: String,
    tokens: Option<Tokens>,
}

#[derive(Clone)]
struct Tokens {
    access: String,
    refresh: String,
    expires_at: u64,
}

struct Page {
    state: String,
    verifier: String,
}

#[derive(PartialEq, Eq)]
enum Asked {
    SignIn,
    Refresh,
}

pub struct Account {
    issuer: Url,
    client_id: String,
    redirect: String,
    session: Option<Session>,
    page: Option<Page>,
    /// The request still to be answered. Any other answer is late and changes nothing.
    asked: Option<(u64, Asked)>,
    requests: u64,
}

impl Account {
    /// `saved` is what the secure storage holds, if anything.
    pub fn new(
        issuer: &str,
        client_id: &str,
        redirect: &str,
        saved: Option<&str>,
    ) -> Result<Self, String> {
        let issuer = Url::parse(issuer)
            .ok()
            .filter(|url| {
                // Debug builds may sign in to a stand-in on this machine.
                url.scheme() == "https"
                    || (cfg!(debug_assertions) && url.host_str() == Some("127.0.0.1"))
            })
            .ok_or("the sign-in address is not valid")?;
        let session = saved
            .map(|saved| Session::read(saved).ok_or("the saved sign-in can't be read"))
            .transpose()?;
        Ok(Self {
            issuer,
            client_id: client_id.into(),
            redirect: redirect.into(),
            session,
            page: None,
            asked: None,
            requests: 0,
        })
    }

    /// The account that owns what is recorded now, also while its session has ended.
    pub fn id(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(|session| session.account.as_str())
    }

    pub fn signed_in(&self) -> bool {
        self.tokens().is_some()
    }

    fn tokens(&self) -> Option<&Tokens> {
        self.session.as_ref()?.tokens.as_ref()
    }

    /// The page to show. `provider` ("google", "github") goes straight there.
    pub fn sign_in(&mut self, provider: Option<&str>) -> Result<String, String> {
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        let page = Page {
            state: uuid::Uuid::new_v4().to_string(),
            verifier: URL_SAFE_NO_PAD.encode(bytes),
        };
        let scope = match provider {
            Some("google") => format!("{SCOPE} {CALENDAR_SCOPE}"),
            _ => SCOPE.into(),
        };
        let mut url = self.address("/authorize")?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", &self.redirect)
            .append_pair("scope", &scope)
            .append_pair("state", &page.state)
            .append_pair("code_challenge", &challenge(&page.verifier))
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", AUDIENCE);
        if let Some(provider) = provider {
            url.query_pairs_mut().append_pair("provider", provider);
        }
        self.page = Some(page);
        Ok(url.into())
    }

    /// Takes the address the page came back to. It is good once, and only for the page shown last.
    pub fn came_back(&mut self, address: &str) -> Result<Request, String> {
        let page = self.page.take().ok_or(NOT_FINISHED)?;
        let mut address = Url::parse(address).map_err(|_| NOT_FINISHED)?;
        let param = |name: &str| {
            address
                .query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        let code = param("code").filter(|code| !code.is_empty() && code.len() <= 2048);
        let same_page = param("state").as_deref() == Some(&page.state);
        address.set_query(None);
        address.set_fragment(None);
        if !same_page || address.as_str() != self.redirect {
            return Err(NOT_FINISHED.into());
        }
        let code = code.ok_or(NOT_FINISHED)?;
        let redirect = self.redirect.clone();
        self.request(
            Asked::SignIn,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("code_verifier", &page.verifier),
                ("resource", AUDIENCE),
            ],
        )
    }

    /// A token good for at least a minute. `refused` is one that was just answered 401.
    pub fn token(&mut self, refused: Option<&str>, now: u64) -> Result<Token, String> {
        let Some(tokens) = self.tokens() else {
            return Ok(Token::SignedOut);
        };
        if tokens.expires_at > now + REFRESH_EARLY_SECONDS && refused != Some(&tokens.access) {
            return Ok(Token::Ready(tokens.access.clone()));
        }
        // A refresh token works once, so never two requests at once.
        if matches!(self.asked, Some((_, Asked::Refresh))) {
            return Ok(Token::Wait);
        }
        let refresh = tokens.refresh.clone();
        self.request(
            Asked::Refresh,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("resource", AUDIENCE),
            ],
        )
        .map(Token::Refresh)
    }

    /// Takes the answer to request `id`; `status` is 0 when none came. Some is what the secure storage
    /// must hold from now on, saved before anything else happens. None changes nothing: offline, a
    /// fault on the other end, or late.
    pub fn answered(
        &mut self,
        id: u64,
        status: u16,
        body: &[u8],
        now: u64,
    ) -> Result<Option<String>, String> {
        let Some((_, asked)) = self.asked.take_if(|(asked, _)| *asked == id) else {
            return Ok(None);
        };
        let session = match (status, &asked) {
            (200, _) => {
                let old = self
                    .tokens()
                    .filter(|_| asked == Asked::Refresh)
                    .map(|tokens| tokens.refresh.clone());
                let session = Session::granted(body, old, now).ok_or(DID_NOT_WORK)?;
                if asked == Asked::Refresh && self.id() != Some(&session.account) {
                    return Err(DID_NOT_WORK.into());
                }
                session
            }
            // The one way a session ends by itself. Its recordings wait for the same person.
            (400 | 401, Asked::Refresh) => Session {
                account: self.id().ok_or(DID_NOT_WORK)?.into(),
                tokens: None,
            },
            (_, Asked::Refresh) => return Ok(None),
            (0, Asked::SignIn) => {
                return Err("Takeaway couldn't reach sign-in. Check your connection.".into());
            }
            (_, Asked::SignIn) => return Err(DID_NOT_WORK.into()),
        };
        let saved = session.write();
        self.session = Some(session);
        Ok(Some(saved))
    }

    /// Forgets the person here at once, online or not. The request ends the session for good;
    /// its answer doesn't matter.
    pub fn sign_out(&mut self) -> Result<Option<Request>, String> {
        self.page = None;
        self.asked = None;
        let Some(tokens) = self.session.take().and_then(|session| session.tokens) else {
            return Ok(None);
        };
        let request = self.request(Asked::SignIn, &[("token", &tokens.refresh)])?;
        self.asked = None;
        Ok(Some(request))
    }

    fn request(&mut self, asked: Asked, form: &[(&str, &str)]) -> Result<Request, String> {
        let url = self.address("/oauth/token")?.into();
        self.requests += 1;
        self.asked = Some((self.requests, asked));
        Ok(Request {
            id: self.requests,
            url,
            form: form_urlencoded::Serializer::new(String::new())
                .extend_pairs(form)
                .append_pair("client_id", &self.client_id)
                .finish(),
        })
    }

    fn address(&self, path: &str) -> Result<Url, String> {
        self.issuer
            .join(path)
            .map_err(|_| "the sign-in address is not valid".into())
    }
}

const NOT_FINISHED: &str = "Sign-in wasn't finished. Try again.";
const DID_NOT_WORK: &str = "Sign-in didn't work. Try again.";

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

impl Session {
    /// `old_refresh` stays when no new one is given.
    fn granted(body: &[u8], old_refresh: Option<String>, now: u64) -> Option<Self> {
        let body: Value = serde_json::from_slice(body).ok()?;
        let access = body["access_token"].as_str()?;
        // Read only to name the signed-in person on this phone; nothing is allowed on its strength.
        let claims = URL_SAFE_NO_PAD.decode(access.split('.').nth(1)?).ok()?;
        let claims: Value = serde_json::from_slice(&claims).ok()?;
        let account = claims["sub"].as_str().filter(|id| !id.is_empty())?;
        Some(Self {
            account: account.into(),
            tokens: Some(Tokens {
                access: access.into(),
                refresh: body["refresh_token"]
                    .as_str()
                    .map(Into::into)
                    .or(old_refresh)?,
                expires_at: now + body["expires_in"].as_u64().unwrap_or(600),
            }),
        })
    }

    fn write(&self) -> String {
        let tokens = self.tokens.as_ref().map(|tokens| {
            json!({
                "access": tokens.access,
                "refresh": tokens.refresh,
                "expires_at": tokens.expires_at,
            })
        });
        json!({ "account": self.account, "tokens": tokens }).to_string()
    }

    fn read(saved: &str) -> Option<Self> {
        let saved: Value = serde_json::from_str(saved).ok()?;
        let tokens = &saved["tokens"];
        Some(Self {
            account: saved["account"].as_str()?.into(),
            tokens: if tokens.is_null() {
                None
            } else {
                Some(Tokens {
                    access: tokens["access"].as_str()?.into(),
                    refresh: tokens["refresh"].as_str()?.into(),
                    expires_at: tokens["expires_at"].as_u64()?,
                })
            },
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const REDIRECT: &str = "ai.theconveniencestore.takeaway.staging:/oauth/callback";
    const NOW: u64 = 1_800_000_000;

    pub fn account(saved: Option<&str>) -> Account {
        Account::new(
            "https://accounts.example.com",
            "takeaway-mobile-staging",
            REDIRECT,
            saved,
        )
        .unwrap()
    }

    fn grant(id: &str, access: &str, refresh: &str) -> String {
        json!({
            "access_token": token(id, access),
            "refresh_token": refresh,
            "expires_in": 600,
        })
        .to_string()
    }

    fn token(id: &str, name: &str) -> String {
        let claims = URL_SAFE_NO_PAD.encode(json!({ "sub": id }).to_string());
        format!("{name}.{claims}.signature")
    }

    pub fn sign_in(account: &mut Account, id: &str, now: u64) -> String {
        let page = Url::parse(&account.sign_in(None).unwrap()).unwrap();
        let state = param(&page, "state");
        let request = account
            .came_back(&format!("{REDIRECT}?code=c1&state={state}"))
            .unwrap();
        account
            .answered(request.id, 200, grant(id, "a1", "r1").as_bytes(), now)
            .unwrap()
            .unwrap()
    }

    fn param(url: &Url, name: &str) -> String {
        let mut pairs = url.query_pairs();
        pairs.find(|(key, _)| key == name).unwrap().1.into_owned()
    }

    fn form(request: &Request, name: &str) -> String {
        param(
            &Url::parse(&format!("https://form/?{}", request.form)).unwrap(),
            name,
        )
    }

    #[test]
    fn signing_in_proves_it_is_the_same_page_and_survives_a_relaunch() {
        let mut account = account(None);
        assert_eq!(account.token(None, NOW), Ok(Token::SignedOut));
        let page = Url::parse(&account.sign_in(Some("google")).unwrap()).unwrap();
        assert_eq!(page.path(), "/authorize");
        assert_eq!(param(&page, "provider"), "google");
        assert!(param(&page, "scope").ends_with(CALENDAR_SCOPE));
        let email = Url::parse(&super::tests::account(None).sign_in(None).unwrap()).unwrap();
        assert!(!param(&email, "scope").contains("calendar"));
        assert_eq!(param(&page, "redirect_uri"), REDIRECT);
        let state = param(&page, "state");
        let request = account
            .came_back(&format!("{REDIRECT}?code=a%2Bb&state={state}"))
            .unwrap();
        assert_eq!(request.url, "https://accounts.example.com/oauth/token");
        assert_eq!(form(&request, "code"), "a+b");
        assert_eq!(form(&request, "client_id"), "takeaway-mobile-staging");
        assert_eq!(
            challenge(&form(&request, "code_verifier")),
            param(&page, "code_challenge")
        );
        // check-clean:allow-start the published example in RFC 7636, appendix B
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        // check-clean:allow-end
        let saved = account
            .answered(request.id, 200, grant("usr_1", "a1", "r1").as_bytes(), NOW)
            .unwrap()
            .unwrap();
        let mut relaunched = super::tests::account(Some(&saved));
        assert_eq!(relaunched.id(), Some("usr_1"));
        assert_eq!(
            relaunched.token(None, NOW),
            Ok(Token::Ready(token("usr_1", "a1")))
        );
    }

    #[test]
    fn an_answer_to_another_page_or_a_refusal_signs_nobody_in() {
        for address in [
            format!("{REDIRECT}?code=c1&state=other"),
            format!("{REDIRECT}?error=access_denied&state=STATE"),
            format!("{REDIRECT}?code=&state=STATE"),
            "other.app:/oauth/callback?code=c1&state=STATE".into(),
        ] {
            let mut account = account(None);
            let page = Url::parse(&account.sign_in(None).unwrap()).unwrap();
            let address = address.replace("STATE", &param(&page, "state"));
            assert!(account.came_back(&address).is_err(), "{address}");
            let good = format!("{REDIRECT}?code=c1&state={}", param(&page, "state"));
            assert!(account.came_back(&good).is_err(), "good once only");
        }
        let http = Account::new("http://accounts.example.com", "c", REDIRECT, None);
        assert!(http.is_err());
        // A torn saved value is not a sign-out: the caller must not write over it.
        assert!(Account::new("https://a.example.com", "c", REDIRECT, Some("{")).is_err());
    }

    #[test]
    fn a_token_is_renewed_once_and_only_a_refusal_ends_the_session() {
        let mut account = account(None);
        sign_in(&mut account, "usr_1", NOW);
        let late = NOW + 560;
        let Ok(Token::Refresh(request)) = account.token(None, late) else {
            panic!("not renewed");
        };
        assert_eq!(form(&request, "refresh_token"), "r1");
        assert_eq!(account.token(None, late), Ok(Token::Wait));
        for status in [0, 503] {
            let id = account.asked.as_ref().unwrap().0;
            assert_eq!(account.answered(id, status, b"", late), Ok(None));
            assert!(matches!(account.token(None, late), Ok(Token::Refresh(_))));
        }
        // The first request's answer comes after all: it is late.
        let answer = grant("usr_1", "a2", "r2");
        assert_eq!(
            account.answered(request.id, 200, answer.as_bytes(), late),
            Ok(None)
        );
        let id = account.asked.as_ref().unwrap().0;
        account
            .answered(id, 200, answer.as_bytes(), late)
            .unwrap()
            .unwrap();
        let renewed = token("usr_1", "a2");
        assert_eq!(account.token(None, late), Ok(Token::Ready(renewed.clone())));

        // A token still in date is refused, and then so is the session.
        let Ok(Token::Refresh(request)) = account.token(Some(&renewed), late) else {
            panic!("not renewed");
        };
        assert_eq!(form(&request, "refresh_token"), "r2");
        let saved = account
            .answered(request.id, 400, b"{}", late)
            .unwrap()
            .unwrap();
        assert_eq!(account.token(None, late), Ok(Token::SignedOut));
        assert!(!saved.contains("r2"));
        let relaunched = super::tests::account(Some(&saved));
        assert!(!relaunched.signed_in());
        assert_eq!(relaunched.id(), Some("usr_1"), "its recordings stay theirs");
    }

    #[test]
    fn signing_out_forgets_the_person_whatever_is_still_under_way() {
        let mut account = account(None);
        sign_in(&mut account, "usr_1", NOW);
        let Ok(Token::Refresh(refresh)) = account.token(None, NOW + 600) else {
            panic!("not renewed");
        };
        let revoke = account.sign_out().unwrap().unwrap();
        assert_eq!(form(&revoke, "token"), "r1");
        let answer = grant("usr_1", "a2", "r2");
        for id in [refresh.id, revoke.id] {
            assert_eq!(
                account.answered(id, 200, answer.as_bytes(), NOW + 600),
                Ok(None)
            );
        }
        assert_eq!(account.id(), None);
        assert_eq!(account.sign_out(), Ok(None));
    }
}
