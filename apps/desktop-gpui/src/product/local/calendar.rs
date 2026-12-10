use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use chrono::{DateTime, Utc};
use desktop_runtime::{CancellationToken, Result, RuntimeHandle, ServiceError};
use serde_json::{Value, json};
use takeaway_calendar::{CalendarEvent, CalendarListItem, CalendarProviderType, EventFilter};
use takeaway_calendar_interface::{AttendeeRole, EventStatus};
use takeaway_db_execute::TransactionStatement as DbStatement;
use uuid::Uuid;

use super::failure;
use crate::product::services::Scope;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarSyncIssue {
    SyncFailed,
}

impl CalendarSyncIssue {
    pub fn message(self) -> &'static str {
        crate::i18n::t_static(
            crate::i18n::active_locale(),
            "Some calendars could not sync. Refresh to try again.",
        )
    }
}

#[derive(Clone, Debug, Default)]
struct ConnectionSyncIssues {
    discovery: Option<CalendarSyncIssue>,
    calendars: BTreeMap<String, CalendarSyncIssue>,
}

impl ConnectionSyncIssues {
    fn effective(&self) -> Option<CalendarSyncIssue> {
        self.discovery.or(self.calendars.values().copied().next())
    }

    fn is_empty(&self) -> bool {
        self.discovery.is_none() && self.calendars.is_empty()
    }
}

#[derive(Clone)]
pub struct CalendarService {
    page: Arc<Mutex<(Scope, usize)>>,
    sync_issues: Arc<Mutex<BTreeMap<String, ConnectionSyncIssues>>>,
    /// The platform sign-in, which hands out Google and Outlook calendar tokens.
    google: Option<Arc<crate::product::platform::Platform>>,
    http: reqwest::Client,
}

/// The one Google connection: the calendars of the Google account linked to the sign-in.
pub const GOOGLE_CONNECTION: &str = "google";
/// The one Outlook connection, the same way.
pub const OUTLOOK_CONNECTION: &str = "outlook";

impl CalendarService {
    pub fn connection_key(provider: CalendarProviderType, connection: &str) -> String {
        format!("{}:{connection}", super::provider_id(provider))
    }

    pub fn set_sync_issue(
        &self,
        provider: CalendarProviderType,
        connection: &str,
        issue: Option<CalendarSyncIssue>,
    ) {
        let mut issues = self
            .sync_issues
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let key = Self::connection_key(provider, connection);
        match issue {
            Some(issue) => {
                issues.entry(key).or_default().discovery = Some(issue);
            }
            None => {
                issues.remove(&key);
            }
        }
    }

    pub fn set_discovery_issue(
        &self,
        provider: CalendarProviderType,
        connection: &str,
        issue: Option<CalendarSyncIssue>,
    ) {
        let mut issues = self
            .sync_issues
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let key = Self::connection_key(provider, connection);
        match issue {
            Some(issue) => {
                issues.entry(key).or_default().discovery = Some(issue);
            }
            None => {
                if let Some(entry) = issues.get_mut(&key) {
                    entry.discovery = None;
                    if entry.is_empty() {
                        issues.remove(&key);
                    }
                }
            }
        }
    }

    pub fn set_calendar_issue(
        &self,
        provider: CalendarProviderType,
        connection: &str,
        calendar_id: &str,
        issue: Option<CalendarSyncIssue>,
    ) {
        let mut issues = self
            .sync_issues
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let key = Self::connection_key(provider, connection);
        match issue {
            Some(issue) => {
                issues
                    .entry(key)
                    .or_default()
                    .calendars
                    .insert(calendar_id.to_owned(), issue);
            }
            None => {
                if let Some(entry) = issues.get_mut(&key) {
                    entry.calendars.remove(calendar_id);
                    if entry.is_empty() {
                        issues.remove(&key);
                    }
                }
            }
        }
    }

    pub fn prune_calendar_issues(
        &self,
        provider: CalendarProviderType,
        connection: &str,
        enabled_ids: &[String],
    ) {
        let mut issues = self
            .sync_issues
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let key = Self::connection_key(provider, connection);
        if let Some(entry) = issues.get_mut(&key) {
            let active: BTreeSet<&str> = enabled_ids.iter().map(String::as_str).collect();
            entry
                .calendars
                .retain(|calendar_id, _| active.contains(calendar_id.as_str()));
            if entry.is_empty() {
                issues.remove(&key);
            }
        }
    }

    pub fn record_discovery_success(
        &self,
        provider: CalendarProviderType,
        connection: &str,
        calendars: &[Value],
    ) {
        self.set_discovery_issue(provider, connection, None);
        let enabled_ids: Vec<String> = calendars
            .iter()
            .filter(|calendar| calendar["enabled"].as_bool().unwrap_or(false))
            .filter_map(|calendar| calendar["id"].as_str().map(str::to_owned))
            .collect();
        self.prune_calendar_issues(provider, connection, &enabled_ids);
    }

    pub fn sync_issue(
        &self,
        provider: CalendarProviderType,
        connection: &str,
    ) -> Option<CalendarSyncIssue> {
        let issues = self
            .sync_issues
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        issues
            .get(&Self::connection_key(provider, connection))
            .and_then(ConnectionSyncIssues::effective)
    }

    pub fn sync_issues(&self) -> BTreeMap<String, CalendarSyncIssue> {
        self.sync_issues
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .filter_map(|(key, entry)| entry.effective().map(|issue| (key.clone(), issue)))
            .collect()
    }

    async fn enabled_calendar_ids(
        &self,
        runtime: &RuntimeHandle,
        provider: CalendarProviderType,
        connection: String,
    ) -> Result<Vec<String>> {
        let provider = super::provider_id(provider);
        runtime
            .submit(move |services| async move {
                let rows = services
                    .executor
                    .execute(
                        "SELECT id FROM calendars WHERE provider=? AND connection_id=? AND enabled=1 AND deleted_at IS NULL ORDER BY id".into(),
                        vec![json!(provider), json!(connection)],
                    )
                    .await
                    .map_err(failure)?;
                Ok(rows
                    .into_iter()
                    .filter_map(|row| row["id"].as_str().map(str::to_owned))
                    .collect())
            })?
            .receive()
            .await
    }

    /// Discovers calendars and refreshes enabled calendars across `accounts`, keeping healthy
    /// accounts and calendars syncing when an individual read fails and preserving cached events
    /// for failed reads.
    pub async fn sync_accounts(
        &self,
        runtime: &RuntimeHandle,
        accounts: Vec<(CalendarProviderType, String)>,
        range: Option<(DateTime<Utc>, DateTime<Utc>)>,
        cancel: CancellationToken,
    ) -> Result<()> {
        for (provider, connection) in accounts {
            if cancel.is_cancelled() {
                return Err(ServiceError::Cancelled);
            }
            let mut discovery_issue = match self
                .discover(runtime, provider, connection.clone(), cancel.clone())
                .await
            {
                Ok(_) => None,
                Err(ServiceError::Cancelled) => return Err(ServiceError::Cancelled),
                Err(_) => Some(CalendarSyncIssue::SyncFailed),
            };
            let enabled_ids = match self
                .enabled_calendar_ids(runtime, provider, connection.clone())
                .await
            {
                Ok(ids) => {
                    self.prune_calendar_issues(provider, &connection, &ids);
                    ids
                }
                Err(ServiceError::Cancelled) => return Err(ServiceError::Cancelled),
                Err(_) => {
                    discovery_issue = Some(CalendarSyncIssue::SyncFailed);
                    Vec::new()
                }
            };
            self.set_discovery_issue(provider, &connection, discovery_issue);
            for id in enabled_ids {
                if cancel.is_cancelled() {
                    return Err(ServiceError::Cancelled);
                }
                match self
                    .refresh(runtime, id.clone(), range, cancel.clone())
                    .await
                {
                    Ok(()) => self.set_calendar_issue(provider, &connection, &id, None),
                    Err(ServiceError::Cancelled) => return Err(ServiceError::Cancelled),
                    Err(_) => self.set_calendar_issue(
                        provider,
                        &connection,
                        &id,
                        Some(CalendarSyncIssue::SyncFailed),
                    ),
                }
            }
        }
        Ok(())
    }

    pub fn new() -> Self {
        Self {
            page: Arc::new(Mutex::new((Scope::default(), 0))),
            sync_issues: Arc::new(Mutex::new(BTreeMap::new())),
            google: None,
            http: reqwest::Client::new(),
        }
    }

    pub fn with_google(mut self, platform: Arc<crate::product::platform::Platform>) -> Self {
        self.google = Some(platform);
        self
    }

    /// Whether a Google Calendar is connected to the signed-in account.
    pub async fn google_calendar(&self) -> Result<crate::product::platform::GoogleCalendar> {
        match &self.google {
            Some(platform) => platform.google_calendar().await,
            None => Ok(crate::product::platform::GoogleCalendar::SignIn),
        }
    }

    /// Where to send the person to connect a Google Calendar.
    pub fn google_connect_url(&self) -> Option<reqwest::Url> {
        self.google
            .as_ref()
            .and_then(|platform| platform.google_connect_url().ok())
    }

    /// Whether an Outlook calendar is connected to the signed-in account.
    pub async fn outlook_calendar(&self) -> Result<crate::product::platform::OutlookCalendar> {
        match &self.google {
            Some(platform) => platform.outlook_calendar().await,
            None => Ok(crate::product::platform::OutlookCalendar::SignIn),
        }
    }

    /// Where to send the person to connect an Outlook calendar.
    pub fn outlook_connect_url(&self) -> Option<reqwest::Url> {
        self.google
            .as_ref()
            .and_then(|platform| platform.outlook_connect_url().ok())
    }

    /// Every page of a Microsoft Graph list, read with a fresh token, times in UTC.
    async fn outlook_pages(
        &self,
        path: &str,
        query: &[(&str, String)],
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>> {
        use crate::product::platform::OutlookCalendar;
        let Some(platform) = &self.google else {
            return Err(failure("Sign in to read your Outlook calendar."));
        };
        let OutlookCalendar::Token(token) = platform.outlook_calendar().await? else {
            return Err(failure("Outlook calendar isn't connected."));
        };
        let mut address =
            reqwest::Url::parse(&format!("{}{path}", takeaway_calendar::outlook::API))
                .map_err(|_| failure("Invalid Outlook calendar address"))?;
        address.query_pairs_mut().extend_pairs(query);
        let mut pages = Vec::new();
        loop {
            if cancel.is_cancelled() {
                return Err(ServiceError::Cancelled);
            }
            let response = self
                .http
                .get(address)
                .bearer_auth(&token)
                .header("Prefer", "outlook.timezone=\"UTC\"")
                .send()
                .await
                .map_err(|_| failure("Takeaway couldn't reach Outlook."))?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                // Revoked: the next sync asks the platform, which then says it's gone.
                platform.forget_outlook_calendar().await;
                return Err(failure("Outlook calendar access ended. Connect it again."));
            }
            if !response.status().is_success() {
                return Err(failure("Outlook calendar didn't answer. Try again soon."));
            }
            let page: Value = response
                .json()
                .await
                .map_err(|_| failure("Outlook sent an answer Takeaway couldn't read."))?;
            // The token only goes back to Graph itself, wherever the next link points.
            let next = page["@odata.nextLink"]
                .as_str()
                .filter(|next| next.starts_with(takeaway_calendar::outlook::API))
                .and_then(|next| reqwest::Url::parse(next).ok());
            pages.push(page);
            // shortcut: stops after 20 pages, far past a month of any calendar.
            match next {
                Some(next) if pages.len() < 20 => address = next,
                _ => return Ok(pages),
            }
        }
    }

    /// Every page of a Google Calendar API list, read with a fresh token.
    async fn google_pages(
        &self,
        path: &str,
        query: &[(&str, String)],
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>> {
        use crate::product::platform::GoogleCalendar;
        let Some(platform) = &self.google else {
            return Err(failure("Sign in to read Google Calendar."));
        };
        let GoogleCalendar::Token(token) = platform.google_calendar().await? else {
            return Err(failure("Google Calendar isn't connected."));
        };
        let url = format!("{}{path}", takeaway_calendar::google::API);
        let mut pages = Vec::new();
        let mut next: Option<String> = None;
        loop {
            if cancel.is_cancelled() {
                return Err(ServiceError::Cancelled);
            }
            let mut address = reqwest::Url::parse(&url)
                .map_err(|_| failure("Invalid Google Calendar address"))?;
            {
                let mut pairs = address.query_pairs_mut();
                for (key, value) in query {
                    pairs.append_pair(key, value);
                }
                if let Some(next) = &next {
                    pairs.append_pair("pageToken", next);
                }
            }
            let response = self
                .http
                .get(address)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|_| failure("Takeaway couldn't reach Google Calendar."))?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                // Revoked: the next sync asks the platform, which then says it's gone.
                platform.forget_google_calendar().await;
                return Err(failure("Google Calendar access ended. Connect it again."));
            }
            if !response.status().is_success() {
                return Err(failure("Google Calendar didn't answer. Try again soon."));
            }
            let page: Value = response
                .json()
                .await
                .map_err(|_| failure("Google Calendar sent an answer Takeaway couldn't read."))?;
            next = page["nextPageToken"].as_str().map(str::to_owned);
            pages.push(page);
            // shortcut: stops after 20 pages (50k events), far past a month of any calendar.
            if next.is_none() || pages.len() >= 20 {
                return Ok(pages);
            }
        }
    }

    pub fn page(&self, scope: &Scope) -> Result<usize> {
        let mut state = self.page.lock().map_err(|_| ServiceError::Closed)?;
        if &state.0 != scope {
            *state = (scope.clone(), 0);
        }
        Ok(state.1)
    }

    pub fn set_page(&self, scope: Scope, offset: usize) -> Result<()> {
        *self.page.lock().map_err(|_| ServiceError::Closed)? = (scope, offset);
        Ok(())
    }

    pub async fn discover(
        &self,
        runtime: &RuntimeHandle,
        provider: CalendarProviderType,
        connection: String,
        cancel: CancellationToken,
    ) -> Result<Vec<Value>> {
        let calendars = self.calendars(provider, cancel.clone()).await?;
        runtime
            .submit(move |services| async move {
                let provider_name = super::provider_id(provider);
                let mut rows = Vec::new();
                let mut statements = Vec::new();
                let ids = serde_json::to_string(
                    &calendars
                        .iter()
                        .map(|calendar| &calendar.id)
                        .collect::<Vec<_>>(),
                )
                .map_err(failure)?;
                statements.push(DbStatement {
                    expected_rows_affected: None,
                    sql: "UPDATE calendars SET deleted_at=strftime('%Y-%m-%dT%H:%M:%SZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE provider=? AND connection_id=? AND deleted_at IS NULL AND tracking_id_calendar NOT IN (SELECT value FROM json_each(?))".into(),
                    params: vec![json!(provider_name), json!(connection), json!(ids)],
                });
                statements.push(DbStatement {
                    expected_rows_affected: None,
                    sql: "UPDATE events SET deleted_at=strftime('%Y-%m-%dT%H:%M:%SZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE calendar_id IN (SELECT id FROM calendars WHERE provider=? AND connection_id=? AND deleted_at IS NOT NULL) AND deleted_at IS NULL".into(),
                    params: vec![json!(provider_name), json!(connection)],
                });
                for calendar in calendars {
                    if cancel.is_cancelled() {
                        return Err(ServiceError::Cancelled);
                    }
                    let existing = services
                        .executor
                        .execute(
                            "SELECT * FROM calendars WHERE provider=? AND connection_id=? AND tracking_id_calendar=?".into(),
                            vec![json!(provider_name), json!(connection), json!(calendar.id)],
                        )
                        .await
                        .map_err(failure)?;
                    if existing.len() > 1 {
                        return Err(ServiceError::Conflict);
                    }
                    let id = existing
                        .first()
                        .and_then(|row| row["id"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| Uuid::new_v4().to_string());
                    // A calendar seen before keeps its switch; a new primary calendar starts on,
                    // so connecting Google needs no further setup.
                    let enabled = match existing.first() {
                        Some(row) => row["deleted_at"].is_null() && row["enabled"].as_i64() == Some(1),
                        None => calendar.is_primary == Some(true),
                    };
                    statements.push(DbStatement {
                        expected_rows_affected: None,
                        sql: "INSERT INTO calendars (id,tracking_id_calendar,name,enabled,provider,source,color,connection_id) VALUES (?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,source=excluded.source,color=excluded.color,enabled=excluded.enabled,connection_id=excluded.connection_id,deleted_at=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now')".into(),
                        params: vec![
                            json!(id),
                            json!(calendar.id),
                            json!(calendar.title),
                            json!(enabled as i64),
                            json!(provider_name),
                            json!(calendar.source.unwrap_or_default()),
                            json!(calendar.color.unwrap_or_else(|| "#888".into())),
                            json!(connection),
                        ],
                    });
                    rows.push(json!({
                        "id": id,
                        "name": calendar.title,
                        "enabled": enabled,
                        "provider": provider_name,
                        "connection": connection,
                    }));
                }
                if cancel.is_cancelled() {
                    return Err(ServiceError::Cancelled);
                }
                services
                    .executor
                    .execute_transaction(statements)
                    .await
                    .map_err(failure)?;
                Ok(rows)
            })?
            .receive()
            .await
    }

    pub async fn toggle(
        &self,
        runtime: &RuntimeHandle,
        id: String,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.apply_selection(runtime, id, None, None, cancel).await
    }

    /// Refetches the calendar's events in `range`, or a week back and a month ahead.
    pub async fn refresh(
        &self,
        runtime: &RuntimeHandle,
        id: String,
        range: Option<(DateTime<Utc>, DateTime<Utc>)>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.apply_selection(runtime, id, Some(true), range, cancel)
            .await
    }

    async fn apply_selection(
        &self,
        runtime: &RuntimeHandle,
        id: String,
        desired: Option<bool>,
        range: Option<(DateTime<Utc>, DateTime<Utc>)>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let lookup = id.clone();
        let row = runtime
            .submit(move |services| async move {
                services
                    .executor
                    .execute(
                        "SELECT * FROM calendars WHERE id=? AND deleted_at IS NULL".into(),
                        vec![json!(lookup)],
                    )
                    .await
                    .map_err(failure)?
                    .into_iter()
                    .next()
                    .ok_or(ServiceError::Conflict)
            })?
            .receive()
            .await?;
        let previous = row["enabled"].as_i64() == Some(1);
        if desired.is_some() && !previous {
            return Err(ServiceError::Conflict);
        }
        let enabled = desired.unwrap_or(!previous);
        let provider = super::parse_provider(row["provider"].as_str().unwrap_or(""))?;
        let connection_id = row["connection_id"].as_str().unwrap_or("").to_owned();
        let (from, to) = range.unwrap_or_else(|| {
            let from = Utc::now() - chrono::Duration::days(7);
            (from, from + chrono::Duration::days(37))
        });
        let events = if enabled {
            self.events(
                provider,
                EventFilter {
                    from,
                    to,
                    calendar_tracking_id: row["tracking_id_calendar"]
                        .as_str()
                        .ok_or(ServiceError::Conflict)?
                        .into(),
                },
                cancel.clone(),
            )
            .await?
        } else {
            Vec::new()
        };
        // Declined events are not kept, and the attendance
        // observed now gates automatic recording.
        let observed = chrono::Utc::now();
        let events: Vec<_> = events
            .into_iter()
            .filter(|event| {
                event
                    .attendance
                    .as_ref()
                    .map(|attendance| attendance.self_status)
                    != Some(takeaway_calendar_interface::SelfAttendanceStatus::Declined)
            })
            .collect();
        runtime.submit(move |services| async move {
            let now=chrono::Utc::now().to_rfc3339();
            let mut statements=vec![DbStatement {expected_rows_affected:Some(1),sql:"UPDATE calendars SET enabled=?,updated_at=? WHERE id=? AND deleted_at IS NULL AND enabled=? AND connection_id=?".into(),params:vec![json!(enabled as i64),json!(now),json!(id),json!(previous as i64),json!(connection_id)]}];
            if enabled {
                let identities=events.iter().flat_map(|event|std::iter::once(&event.id).chain(event.alias_ids.iter())).collect::<Vec<_>>();
                statements.push(DbStatement{expected_rows_affected:None,sql:"UPDATE events SET deleted_at=?,updated_at=? WHERE calendar_id=? AND deleted_at IS NULL AND julianday(started_at)<=julianday(?) AND julianday(COALESCE(NULLIF(ended_at,''),started_at))>=julianday(?) AND tracking_id_event NOT IN (SELECT value FROM json_each(?))".into(),params:vec![json!(now),json!(now),json!(id),json!(to.to_rfc3339()),json!(from.to_rfc3339()),json!(serde_json::to_string(&identities).map_err(failure)?)]});
                if let Some(migration)=migrate_ignored(&events,&now)? {statements.push(migration);}
            }
            if !enabled {
                statements.push(DbStatement {expected_rows_affected:None,sql:"UPDATE events SET deleted_at=?,updated_at=? WHERE calendar_id=? AND deleted_at IS NULL".into(),params:vec![json!(now),json!(now),json!(id)]});
            }
            for event in events {
                if cancel.is_cancelled() {return Err(ServiceError::Cancelled);}
                let mut identities=event.alias_ids;
                identities.push(event.id.clone());
                let mut existing_ids=Vec::new();
                for tracking_id in identities {
                    let found=services.executor.execute("SELECT id FROM events WHERE calendar_id=? AND tracking_id_event=?".into(),vec![json!(id),json!(tracking_id)]).await.map_err(failure)?;
                    existing_ids.extend(found.into_iter().filter_map(|row|row["id"].as_str().map(str::to_owned)));
                }
                existing_ids.sort();existing_ids.dedup();
                if existing_ids.len()>1 {return Err(ServiceError::Conflict);}
                if existing_ids.is_empty() && event.status==EventStatus::Cancelled {continue;}
                let event_id=existing_ids.pop().unwrap_or_else(||Uuid::new_v4().to_string());
                let organizer_email=event.organizer.as_ref().and_then(|person|person.email.as_ref()).map(|email|email.to_lowercase());
                let mut participants=Vec::new();
                if let Some(person)=event.organizer {participants.push(json!({"name":person.name,"email":person.email,"is_organizer":true,"is_current_user":person.is_current_user}));}
                for person in event.attendees {
                    if person.role==AttendeeRole::NonParticipant || (organizer_email.is_some() && person.email.as_ref().map(|email|email.to_lowercase())==organizer_email) {continue;}
                    participants.push(json!({"name":person.name,"email":person.email,"is_organizer":false,"is_current_user":person.is_current_user}));
                }
                let deleted=if event.status==EventStatus::Cancelled {json!(now)} else {Value::Null};
                let attendance=event.attendance.as_ref().and_then(|attendance|crate::meeting::schedule::attendance::snapshot_json(attendance,observed));
                statements.push(DbStatement {expected_rows_affected:None,sql:"INSERT INTO events (id,tracking_id_event,calendar_id,title,started_at,ended_at,location,meeting_link,description,recurrence_series_id,has_recurrence_rules,is_all_day,provider,participants_json,deleted_at,attendance_json) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET tracking_id_event=excluded.tracking_id_event,title=excluded.title,started_at=excluded.started_at,ended_at=excluded.ended_at,location=excluded.location,meeting_link=excluded.meeting_link,description=excluded.description,recurrence_series_id=excluded.recurrence_series_id,has_recurrence_rules=excluded.has_recurrence_rules,is_all_day=excluded.is_all_day,participants_json=excluded.participants_json,deleted_at=excluded.deleted_at,attendance_json=excluded.attendance_json,updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now')".into(),params:vec![json!(event_id),json!(event.id),json!(id),json!(event.title),json!(event.started_at),json!(event.ended_at),json!(event.location.unwrap_or_default()),json!(event.meeting_link.unwrap_or_default()),json!(event.description.unwrap_or_default()),json!(event.recurring_event_id.unwrap_or_default()),json!(event.has_recurrence_rules as i64),json!(event.is_all_day as i64),json!(super::provider_id(provider)),json!(serde_json::to_string(&participants).map_err(failure)?),deleted,json!(attendance)]});
            }
            if cancel.is_cancelled() {return Err(ServiceError::Cancelled);}
            services.executor.execute_transaction(statements).await.map_err(|error| match error {
                takeaway_db_execute::Error::UnexpectedRowsAffected { statement_index: 0, .. } => ServiceError::Conflict,
                other => failure(other),
            })?;
            Ok(())
        })?.receive().await
    }

    pub fn create_event(
        &self,
        provider: CalendarProviderType,
        input: takeaway_calendar::CreateEventInput,
    ) -> Result<String> {
        takeaway_calendar::create_event(provider, input).map_err(failure)
    }

    pub fn meeting_link(&self, text: &str) -> Option<String> {
        takeaway_calendar::parse_meeting_link(text)
    }

    pub async fn calendars(
        &self,
        provider: CalendarProviderType,
        cancel: CancellationToken,
    ) -> Result<Vec<CalendarListItem>> {
        if cancel.is_cancelled() {
            return Err(ServiceError::Cancelled);
        }
        if provider == CalendarProviderType::Google {
            let pages = self
                .google_pages("/users/me/calendarList", &[], &cancel)
                .await?;
            return Ok(pages
                .iter()
                .flat_map(takeaway_calendar::google::calendars_from_json)
                .collect());
        }
        if provider == CalendarProviderType::Outlook {
            let pages = self.outlook_pages("/me/calendars", &[], &cancel).await?;
            return Ok(pages
                .iter()
                .flat_map(takeaway_calendar::outlook::calendars_from_json)
                .collect());
        }
        takeaway_calendar::list_calendars(provider).map_err(failure)
    }

    pub async fn events(
        &self,
        provider: CalendarProviderType,
        filter: EventFilter,
        cancel: CancellationToken,
    ) -> Result<Vec<CalendarEvent>> {
        if cancel.is_cancelled() {
            return Err(ServiceError::Cancelled);
        }
        if provider == CalendarProviderType::Google {
            let calendar = filter.calendar_tracking_id;
            let path = format!(
                "/calendars/{}/events",
                url::form_urlencoded::byte_serialize(calendar.as_bytes()).collect::<String>()
            );
            let query = [
                ("timeMin", filter.from.to_rfc3339()),
                ("timeMax", filter.to.to_rfc3339()),
                ("singleEvents", "true".to_owned()),
                ("maxResults", "2500".to_owned()),
            ];
            let pages = self.google_pages(&path, &query, &cancel).await?;
            return Ok(pages
                .iter()
                .flat_map(|page| takeaway_calendar::google::events_from_json(&calendar, page))
                .collect());
        }
        if provider == CalendarProviderType::Outlook {
            let calendar = filter.calendar_tracking_id;
            let path = format!(
                "/me/calendars/{}/calendarView",
                url::form_urlencoded::byte_serialize(calendar.as_bytes()).collect::<String>()
            );
            let query = [
                ("startDateTime", filter.from.to_rfc3339()),
                ("endDateTime", filter.to.to_rfc3339()),
                ("$top", "1000".to_owned()),
            ];
            let pages = self.outlook_pages(&path, &query, &cancel).await?;
            return Ok(pages
                .iter()
                .flat_map(|page| takeaway_calendar::outlook::events_from_json(&calendar, page))
                .collect());
        }
        takeaway_calendar::list_events(provider, filter).map_err(failure)
    }
}

impl Default for CalendarService {
    fn default() -> Self {
        Self::new()
    }
}

fn migrate_ignored(events: &[CalendarEvent], now: &str) -> Result<Option<DbStatement>> {
    let mut aliases = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for event in events {
        for old in &event.alias_ids {
            if old == &event.id {
                continue;
            }
            if let Some(previous) = aliases.insert(old, &event.id)
                && previous != &event.id
            {
                ambiguous.insert(old);
            }
        }
    }
    aliases.retain(|id, _| !ambiguous.contains(id));
    if aliases.is_empty() {
        return Ok(None);
    }
    Ok(Some(DbStatement {
        expected_rows_affected:None,
        sql:r#"
WITH current AS (
 SELECT COALESCE(
  (SELECT value_json FROM app_settings WHERE id='ignored_events'),
  '[]'
 ) AS value_json
), aliases AS (
 SELECT key AS old_id,value AS new_id FROM json_each(?)
), entries AS (
 SELECT item.key AS position,item.value,aliases.new_id FROM current,
 json_each(CASE WHEN json_valid(current.value_json) THEN current.value_json ELSE '[]' END) AS item
 LEFT JOIN aliases ON aliases.old_id=json_extract(item.value,'$.tracking_id')
), normalized AS (
 SELECT position,CASE WHEN new_id IS NULL THEN value ELSE json_set(value,'$.tracking_id',new_id) END AS value FROM entries
), ranked AS (
 SELECT value,position,ROW_NUMBER() OVER (
 PARTITION BY json_extract(value,'$.tracking_id'),CASE WHEN json_extract(value,'$.tracking_id') IS NULL THEN position END
 ORDER BY json_extract(value,'$.last_seen') DESC,position) AS rank FROM normalized
)
INSERT INTO app_settings (id,value_json,updated_at)
SELECT 'ignored_events',(SELECT json_group_array(json(value)) FROM (SELECT value FROM ranked WHERE rank=1 ORDER BY position)),?
WHERE EXISTS (SELECT 1 FROM entries WHERE new_id IS NOT NULL)
ON CONFLICT(id) DO UPDATE SET value_json=excluded.value_json,updated_at=excluded.updated_at
"#.into(),
        params:vec![json!(serde_json::to_string(&aliases).map_err(failure)?),json!(now)]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn event_aliases_preserve_ignore_state_and_unrecognized_fields() {
        let event: CalendarEvent = serde_json::from_value(json!({
            "provider":"apple","id":"current","alias_ids":["alias"],"calendar_id":"calendar",
            "external_id":"uid","title":"日本語","started_at":"2026-09-20T12:00:00Z",
            "ended_at":"2026-09-20T13:00:00Z","is_all_day":false,"status":"confirmed",
            "attendees":[],"has_recurrence_rules":false,"raw":"{}"
        }))
        .unwrap();
        let statement = migrate_ignored(std::slice::from_ref(&event), "2026-09-21T00:00:00Z")
            .unwrap()
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: root.path().join("test.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let rows=runtime.submit(move |services|async move {
            services.executor.execute_transaction(vec![
                DbStatement{expected_rows_affected:None,sql:"INSERT INTO app_settings(id,value_json) VALUES ('ignored_events',?)".into(),params:vec![json!(json!([{"tracking_id":"alias","last_seen":"2026-09-20","custom":"preserved"},{"tracking_id":"current","last_seen":"2026-09-19"}]).to_string())]},
                statement
            ]).await.map_err(failure)?;
            services.executor.execute("SELECT value_json FROM app_settings WHERE id='ignored_events'".into(),vec![]).await.map_err(failure)
        }).unwrap().receive().await.unwrap();
        let ignored: Value = serde_json::from_str(rows[0]["value_json"].as_str().unwrap()).unwrap();
        assert_eq!(
            ignored,
            json!([{"tracking_id":"current","last_seen":"2026-09-20","custom":"preserved"}])
        );
        let mut other = event.clone();
        other.id = "ambiguous".into();
        assert!(migrate_ignored(&[event, other], "now").unwrap().is_none());
        runtime.shutdown().await.unwrap();
    }
}
