//! The calendar's account services, provided by the host: Apple Calendar access and the
//! calendar sync. `CalendarSync` shares the sync status between the calendar and its sidebar.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{DateTime, NaiveDate, Utc};
use desktop_runtime::{Result, RuntimeHandle};
use futures::future::BoxFuture;
use gpui::{Context, Task};
use takeaway_calendar::CalendarProviderType;

use super::mutations::failure;
use crate::{
    platform::permissions::{Permission, Status},
    product::local::{LocalServices, calendar::CalendarSyncIssue},
    product::platform::{GoogleCalendar, OutlookCalendar},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppleAccess {
    Authorized,
    Denied,
    NotDetermined,
}

pub trait CalendarAccounts: Send + Sync {
    fn apple_access(&self) -> AppleAccess;
    /// Shows the system prompt when access was never requested.
    fn request_apple(&self) -> BoxFuture<'static, Result<()>>;
    fn open_apple_settings(&self) -> Result<()>;
    fn disconnect_apple(&self) -> BoxFuture<'static, Result<()>>;
    /// Discovers the calendars and refreshes the enabled ones, over
    /// `range` (the calendar's visible days) or the default window.
    fn sync(&self, range: Option<(DateTime<Utc>, DateTime<Utc>)>)
    -> BoxFuture<'static, Result<()>>;
    fn sync_issues(&self) -> BTreeMap<String, CalendarSyncIssue> {
        BTreeMap::new()
    }
    /// Whether the signed-in account has a Google Calendar connected.
    fn google(&self) -> BoxFuture<'static, Result<GoogleCalendar>> {
        Box::pin(async { Ok(GoogleCalendar::SignIn) })
    }
    /// Where to connect a Google Calendar, opened in the browser.
    fn google_connect_url(&self) -> Option<reqwest::Url> {
        None
    }
    /// Whether the signed-in account has an Outlook calendar connected.
    fn outlook(&self) -> BoxFuture<'static, Result<OutlookCalendar>> {
        Box::pin(async { Ok(OutlookCalendar::Unavailable) })
    }
    /// Where to connect an Outlook calendar, opened in the browser.
    fn outlook_connect_url(&self) -> Option<reqwest::Url> {
        None
    }
}

pub struct HostCalendarAccounts {
    runtime: RuntimeHandle,
    local: Arc<LocalServices>,
    /// Disconnecting cannot reset the Calendar permission, so the app
    /// stops syncing Apple Calendar and offers to connect again until the next connect.
    apple_disconnected: Arc<AtomicBool>,
}

impl HostCalendarAccounts {
    pub fn new(runtime: RuntimeHandle, local: Arc<LocalServices>) -> Self {
        Self {
            runtime,
            local,
            apple_disconnected: Arc::default(),
        }
    }
}

fn system_apple_access() -> AppleAccess {
    #[cfg(target_os = "macos")]
    {
        match takeaway_apple_calendar::Handle::authorization_status() {
            takeaway_apple_calendar::CalendarAuthStatus::Authorized => AppleAccess::Authorized,
            takeaway_apple_calendar::CalendarAuthStatus::Denied => AppleAccess::Denied,
            takeaway_apple_calendar::CalendarAuthStatus::NotDetermined => {
                AppleAccess::NotDetermined
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        AppleAccess::NotDetermined
    }
}

impl CalendarAccounts for HostCalendarAccounts {
    fn apple_access(&self) -> AppleAccess {
        if self.apple_disconnected.load(Ordering::Acquire) {
            AppleAccess::NotDetermined
        } else {
            system_apple_access()
        }
    }

    fn request_apple(&self) -> BoxFuture<'static, Result<()>> {
        self.apple_disconnected.store(false, Ordering::Release);
        let permissions = self.local.permissions.clone();
        let job = self.runtime.service(move |_| async move {
            let status =
                tokio::task::spawn_blocking(move || permissions.request(Permission::Calendar))
                    .await
                    .map_err(failure)?;
            match status {
                Status::Denied(error) => Err(failure(error)),
                _ => Ok(()),
            }
        });
        Box::pin(async move { job?.receive().await })
    }

    fn open_apple_settings(&self) -> Result<()> {
        self.local.permissions.open_settings(Permission::Calendar)
    }

    fn disconnect_apple(&self) -> BoxFuture<'static, Result<()>> {
        self.apple_disconnected.store(true, Ordering::Release);
        self.local
            .calendar
            .set_sync_issue(CalendarProviderType::Apple, "apple", None);
        let job = self.runtime.submit(|services| async move {
            services
                .executor
                .execute_transaction(vec![
                    takeaway_db_execute::TransactionStatement {
                        sql: "UPDATE events SET deleted_at=strftime('%Y-%m-%dT%H:%M:%SZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE calendar_id IN (SELECT id FROM calendars WHERE provider='apple') AND deleted_at IS NULL".into(),
                        params: vec![],
                        expected_rows_affected: None,
                    },
                    takeaway_db_execute::TransactionStatement {
                        sql: "UPDATE calendars SET enabled=0,deleted_at=strftime('%Y-%m-%dT%H:%M:%SZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE provider='apple' AND deleted_at IS NULL".into(),
                        params: vec![],
                        expected_rows_affected: None,
                    },
                ])
                .await
                .map_err(failure)?;
            Ok(())
        });
        Box::pin(async move { job?.receive().await })
    }

    fn sync(
        &self,
        range: Option<(DateTime<Utc>, DateTime<Utc>)>,
    ) -> BoxFuture<'static, Result<()>> {
        let calendar = self.local.calendar.clone();
        let runtime = self.runtime.clone();
        let apple = !self.apple_disconnected.load(Ordering::Acquire)
            && system_apple_access() == AppleAccess::Authorized;
        let job = self.runtime.service(move |services| async move {
            let cancel = services.shutdown_requested;
            let mut accounts = Vec::new();
            if apple {
                accounts.push((CalendarProviderType::Apple, "apple".to_owned()));
            }
            // Offline or not connected: Google simply isn't part of this sync.
            if let Ok(GoogleCalendar::Token(_)) = calendar.google_calendar().await {
                accounts.push((
                    CalendarProviderType::Google,
                    crate::product::local::calendar::GOOGLE_CONNECTION.to_owned(),
                ));
            }
            if let Ok(OutlookCalendar::Token(_)) = calendar.outlook_calendar().await {
                accounts.push((
                    CalendarProviderType::Outlook,
                    crate::product::local::calendar::OUTLOOK_CONNECTION.to_owned(),
                ));
            }
            calendar
                .sync_accounts(&runtime, accounts, range, cancel)
                .await
        });
        Box::pin(async move { job?.receive().await })
    }

    fn google(&self) -> BoxFuture<'static, Result<GoogleCalendar>> {
        let calendar = self.local.calendar.clone();
        let job = self
            .runtime
            .service(move |_| async move { calendar.google_calendar().await });
        Box::pin(async move { job?.receive().await })
    }

    fn google_connect_url(&self) -> Option<reqwest::Url> {
        self.local.calendar.google_connect_url()
    }

    fn outlook(&self) -> BoxFuture<'static, Result<OutlookCalendar>> {
        let calendar = self.local.calendar.clone();
        let job = self
            .runtime
            .service(move |_| async move { calendar.outlook_calendar().await });
        Box::pin(async move { job?.receive().await })
    }

    fn outlook_connect_url(&self) -> Option<reqwest::Url> {
        self.local.calendar.outlook_connect_url()
    }

    fn sync_issues(&self) -> BTreeMap<String, CalendarSyncIssue> {
        self.local.calendar.sync_issues()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncStatus {
    #[default]
    Idle,
    Scheduled,
    Syncing,
}

const DEBOUNCE: Duration = Duration::from_secs(5);
/// How long a synced range stays fresh.
const RANGE_STALE: Duration = Duration::from_secs(60);

type Days = (NaiveDate, NaiveDate);

pub struct CalendarSync {
    services: Option<Arc<dyn CalendarAccounts>>,
    syncing: bool,
    debounce: Option<Task<()>>,
    /// When each visible range last synced, and the one waiting for the running sync.
    ranges: HashMap<Days, Instant>,
    queued: Option<Days>,
}

impl CalendarSync {
    pub fn new() -> Self {
        Self {
            services: None,
            syncing: false,
            debounce: None,
            ranges: HashMap::new(),
            queued: None,
        }
    }

    pub fn services(&self) -> Option<Arc<dyn CalendarAccounts>> {
        self.services.clone()
    }

    pub fn set_services(
        &mut self,
        services: Option<Arc<dyn CalendarAccounts>>,
        cx: &mut Context<Self>,
    ) {
        self.services = services;
        self.ranges.clear();
        cx.notify();
    }

    pub fn status(&self) -> SyncStatus {
        if self.syncing {
            SyncStatus::Syncing
        } else if self.debounce.is_some() {
            SyncStatus::Scheduled
        } else {
            SyncStatus::Idle
        }
    }

    pub fn sync_issues(&self) -> BTreeMap<String, CalendarSyncIssue> {
        self.services
            .as_ref()
            .map(|services| services.sync_issues())
            .unwrap_or_default()
    }

    /// Starts a sync unless one is already running. Visible
    /// ranges fetch again afterwards.
    pub fn schedule(&mut self, cx: &mut Context<Self>) {
        self.ranges.clear();
        self.run(None, cx);
    }

    /// Fetches the shown days (`from` to `to`, inclusive)
    /// from the providers, at most once a minute per range, after any running sync.
    pub fn sync_range(&mut self, from: NaiveDate, to: NaiveDate, cx: &mut Context<Self>) {
        let days = (from, to);
        if self.services.is_none()
            || self
                .ranges
                .get(&days)
                .is_some_and(|synced| synced.elapsed() < RANGE_STALE)
        {
            return;
        }
        if self.syncing {
            self.queued = Some(days);
            return;
        }
        self.ranges.insert(days, Instant::now());
        // A day either side covers every timezone, like the calendar's own query.
        let midnight = |day: NaiveDate| day.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc();
        self.run(
            Some((
                midnight(from - chrono::Days::new(1)),
                midnight(to + chrono::Days::new(2)),
            )),
            cx,
        );
    }

    fn run(&mut self, range: Option<(DateTime<Utc>, DateTime<Utc>)>, cx: &mut Context<Self>) {
        let Some(services) = self.services.clone() else {
            return;
        };
        if self.syncing {
            return;
        }
        self.syncing = true;
        cx.notify();
        let job = services.sync(range);
        cx.spawn(async move |this, cx| {
            let _ = job.await;
            let _ = this.update(cx, |this, cx| {
                this.syncing = false;
                cx.notify();
                if let Some((from, to)) = this.queued.take() {
                    this.sync_range(from, to, cx);
                }
            });
        })
        .detach();
    }

    /// Syncs five seconds after the last calendar toggle.
    pub fn schedule_debounced(&mut self, cx: &mut Context<Self>) {
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.debounce = None;
                this.schedule(cx);
            });
        }));
        cx.notify();
    }

    pub fn cancel_debounced(&mut self, cx: &mut Context<Self>) {
        if self.debounce.take().is_some() {
            cx.notify();
        }
    }
}

impl Default for CalendarSync {
    fn default() -> Self {
        Self::new()
    }
}
