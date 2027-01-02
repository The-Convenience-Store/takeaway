use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use desktop_runtime::{CancellationToken, Reply, Result, RuntimeHandle};
use futures::{
    FutureExt,
    future::{Either, select},
};
use gpui::{
    Animation, AnimationExt, App, Context, Entity, EventEmitter, FontWeight, Hsla, MouseButton,
    MouseDownEvent, Pixels, Point, Render, SharedString, Subscription, Transformation, Window,
    anchored, deferred, div, percentage, prelude::*, px, radians, svg,
};
use serde_json::{Value, json};

use super::{
    calendar::calendar_color,
    calendar_accounts::{AppleAccess, CalendarAccounts, CalendarSync, SyncStatus},
    mutations::{statement, transaction},
    resource_list::{dialog_button, glass_dialog, modal},
};
use crate::product::local::calendar::CalendarSyncIssue;
use crate::product::platform::{GoogleCalendar, OutlookCalendar};
use crate::product::settings::{self, Setting};
use crate::ui::a11y::Accessible;
use crate::ui::theme::{Theme, radius, theme};

pub enum CalendarSidebarEvent {
    Back,
    /// Account services are unavailable here; the product Calendar screen explains why.
    Connect,
}

/// Where calendars come from: the Mac's calendar store, and the Google and Microsoft accounts
/// linked to the sign-in.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Provider {
    Apple,
    Google,
    Outlook,
}

impl Provider {
    fn id(self) -> &'static str {
        match self {
            Self::Apple => "apple",
            Self::Google => "google",
            Self::Outlook => "outlook",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Apple => "Apple Calendar",
            Self::Google => "Google Calendar",
            Self::Outlook => "Outlook Calendar",
        }
    }

    pub fn visible() -> Vec<Self> {
        Self::listed(crate::product::local::calendar::OUTLOOK_CALENDAR)
    }

    fn listed(outlook: bool) -> Vec<Self> {
        let all: &[Self] = if cfg!(target_os = "macos") {
            &[Self::Google, Self::Outlook, Self::Apple]
        } else {
            &[Self::Google, Self::Outlook]
        };
        all.iter()
            .copied()
            .filter(|provider| outlook || *provider != Self::Outlook)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarRow {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub enabled: bool,
    pub provider: Arc<str>,
    pub source: Arc<str>,
    pub color: Arc<str>,
    pub connection: Arc<str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarGroup {
    pub source: Arc<str>,
    /// The account the group's calendars came from, when known.
    pub connection: Arc<str>,
    pub calendars: Vec<CalendarRow>,
    pub issue: Option<CalendarSyncIssue>,
}

const SUBSCRIBED: &str = "Subscribed Calendars";

/// Groups a provider's calendars by source.
pub fn groups(provider: Provider, rows: &[CalendarRow]) -> Vec<CalendarGroup> {
    groups_with_issues(provider, rows, &BTreeMap::new())
}

/// Groups a provider's calendars by source, subscriptions last, and attaches its sync issue.
pub fn groups_with_issues(
    provider: Provider,
    rows: &[CalendarRow],
    issues: &BTreeMap<String, CalendarSyncIssue>,
) -> Vec<CalendarGroup> {
    let mut groups = Vec::<CalendarGroup>::new();
    for row in rows.iter().filter(|row| &*row.provider == provider.id()) {
        let source: Arc<str> = if row.source.is_empty() {
            provider.name().into()
        } else {
            row.source.clone()
        };
        let index = match groups
            .iter()
            .position(|group| group.connection == row.connection && group.source == source)
        {
            Some(index) => index,
            None => {
                groups.push(CalendarGroup {
                    source,
                    connection: row.connection.clone(),
                    calendars: vec![],
                    issue: None,
                });
                groups.len() - 1
            }
        };
        groups[index].calendars.push(row.clone());
    }
    groups.sort_by_key(|group| &*group.source == SUBSCRIBED);
    if let Some(&issue) = issues.get("apple:apple") {
        if let Some(group) = groups.first_mut() {
            group.issue = Some(issue);
        } else {
            groups.push(CalendarGroup {
                source: provider.name().into(),
                connection: provider.id().into(),
                calendars: vec![],
                issue: Some(issue),
            });
        }
    }
    groups
}

pub const CALENDAR_QUERY: &str = "SELECT id, name, enabled, provider, source, color, connection_id
    FROM calendars WHERE deleted_at IS NULL ORDER BY name, id LIMIT 500";

fn field(row: &Value, key: &str) -> Arc<str> {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .into()
}

pub fn rows(values: &[Value]) -> Vec<CalendarRow> {
    values
        .iter()
        .map(|row| CalendarRow {
            id: field(row, "id"),
            name: field(row, "name"),
            enabled: row["enabled"] == 1 || row["enabled"] == true,
            provider: field(row, "provider"),
            source: field(row, "source"),
            color: field(row, "color"),
            connection: field(row, "connection_id"),
        })
        .collect()
}

/// Disabling a calendar also tombstones its stored events.
pub fn set_enabled(runtime: &RuntimeHandle, id: Arc<str>, enabled: bool) -> Result<Reply<()>> {
    runtime.submit(move |services| async move {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        transaction(
            &services.executor,
            vec![
                statement(
                    "UPDATE calendars SET enabled = ?, updated_at = ? WHERE id = ? AND deleted_at IS NULL"
                        .into(),
                    vec![json!(enabled), json!(now), json!(id)],
                    Some(1),
                ),
                statement(
                    "UPDATE events SET deleted_at = ?, updated_at = ? WHERE calendar_id = ? AND deleted_at IS NULL AND ? = 0"
                        .into(),
                    vec![json!(now), json!(now), json!(id), json!(enabled)],
                    None,
                ),
            ],
        )
        .await
    })
}

/// One row of an in-app context menu.
#[derive(Clone)]
pub struct MenuItem {
    label: SharedString,
    disabled: bool,
    separator: bool,
    destructive: bool,
}

impl MenuItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            disabled: false,
            separator: false,
            destructive: false,
        }
    }

    pub fn delete(label: impl Into<SharedString>) -> Self {
        Self {
            destructive: true,
            ..Self::new(label)
        }
    }

    pub fn after_separator(mut self) -> Self {
        self.separator = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Stands in for the native context menus, styled like the timeline's note menu.
pub fn context_menu(
    id: &'static str,
    position: Point<Pixels>,
    items: impl IntoIterator<Item = MenuItem>,
    colors: Theme,
    on_select: impl Fn(&usize, &mut Window, &mut App) + 'static,
    on_dismiss: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_select = Rc::new(on_select);
    deferred(
        anchored()
            .position(position)
            .snap_to_window_with_margin(px(8.))
            .child(
                div()
                    .id(id)
                    .role(gpui::Role::Menu)
                    .w(px(224.))
                    .p_1()
                    .rounded(radius::LG)
                    .bg(colors.card)
                    .border_1()
                    .border_color(colors.border)
                    .text_color(colors.popover_foreground)
                    .occlude()
                    .on_mouse_down_out(move |_, window, cx| on_dismiss(&(), window, cx))
                    .children(items.into_iter().enumerate().map(|(index, item)| {
                        let on_select = on_select.clone();
                        div()
                            .when(item.separator, |row| {
                                row.child(div().my_1().h(px(1.)).bg(colors.border))
                            })
                            .child(
                                div()
                                    .id(index)
                                    .a11y_menu_item(item.label.clone())
                                    .a11y_disabled(item.disabled)
                                    .h(px(30.))
                                    .px_3()
                                    .rounded(radius::CONTROL)
                                    .flex()
                                    .items_center()
                                    .text_sm()
                                    .when(item.destructive, |row| {
                                        row.text_color(colors.destructive)
                                    })
                                    .map(|row| {
                                        if item.disabled {
                                            row.opacity(0.5)
                                        } else {
                                            row.cursor_pointer()
                                                .hover(|style| style.bg(colors.accent))
                                                .on_click(move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    on_select(&index, window, cx)
                                                })
                                        }
                                    })
                                    .child(item.label),
                            )
                    })),
            ),
    )
    .with_priority(1)
}

pub struct CalendarSidebar {
    runtime: RuntimeHandle,
    calendars: Arc<[CalendarRow]>,
    open: HashSet<Provider>,
    pending: HashMap<Arc<str>, bool>,
    apple_access: AppleAccess,
    /// The Calendar permission request is in flight.
    apple_pending: bool,
    google: GoogleCalendar,
    /// Hidden until the account says Outlook is offered.
    outlook: OutlookCalendar,
    /// Where the Apple Calendar Reconnect / Disconnect menu is open.
    menu: Option<Point<Pixels>>,
    permission_dialog: bool,
    sync: Entity<CalendarSync>,
    watch_cancel: CancellationToken,
    message: String,
    /// The stored `calendar_meetings_only`, the base its switch saves against.
    meetings_only: Option<Setting>,
    _sync: Subscription,
}

const MEETINGS_ONLY: &str = "calendar_meetings_only";

impl EventEmitter<CalendarSidebarEvent> for CalendarSidebar {}

impl CalendarSidebar {
    pub fn new(runtime: RuntimeHandle, sync: Entity<CalendarSync>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&sync, |_, _, cx| cx.notify());
        Self {
            runtime,
            calendars: Arc::from([]),
            open: Provider::visible().into_iter().collect(),
            pending: HashMap::new(),
            apple_access: AppleAccess::NotDetermined,
            apple_pending: false,
            google: GoogleCalendar::SignIn,
            outlook: OutlookCalendar::Unavailable,
            menu: None,
            permission_dialog: false,
            sync,
            watch_cancel: CancellationToken::new(),
            message: String::new(),
            meetings_only: None,
            _sync: subscription,
        }
    }

    pub fn suspend(&mut self) {
        self.watch_cancel.cancel();
        self.menu = None;
    }

    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.refresh_apple(cx);
        self.refresh_google(cx);
        self.refresh_outlook(cx);
        self.watch_cancel.cancel();
        self.watch_cancel = CancellationToken::new();
        let cancel = self.watch_cancel.clone();
        self.load_meetings_only(cancel.clone(), cx);
        let reply = self.runtime.watch_query(CALENDAR_QUERY.into(), vec![]);
        cx.spawn(async move |this, cx| {
            let mut watch = match async { reply?.receive().await }.await {
                Ok(watch) => watch,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.message = format!("Could not load calendars: {error}");
                        cx.notify();
                    });
                    return;
                }
            };
            loop {
                if cancel.is_cancelled() {
                    break;
                }
                let snapshot = watch.snapshots.borrow_and_update().rows.clone();
                let error = watch
                    .terminal_error()
                    .or_else(|| watch.errors.try_recv().ok());
                if this
                    .update(cx, |this, cx| {
                        match error {
                            Some(error) => {
                                this.message = format!("Could not load calendars: {error}")
                            }
                            None => this.replace(rows(&snapshot)),
                        }
                        cx.notify();
                    })
                    .is_err()
                    || watch.terminal_error().is_some()
                {
                    break;
                }
                match select(
                    watch.snapshots.changed().boxed(),
                    cancel.cancelled().boxed(),
                )
                .await
                {
                    Either::Left((Ok(()), _)) => {}
                    _ => break,
                }
            }
            let _ = watch.unsubscribe().await;
        })
        .detach();
    }

    fn services(&self, cx: &App) -> Option<Arc<dyn CalendarAccounts>> {
        self.sync.read(cx).services()
    }

    fn refresh_apple(&mut self, cx: &App) {
        self.apple_access = match self.services(cx) {
            Some(services) => services.apple_access(),
            None if apple_authorized() => AppleAccess::Authorized,
            None => AppleAccess::NotDetermined,
        };
    }

    fn refresh_google(&mut self, cx: &mut Context<Self>) {
        let Some(services) = self.services(cx) else {
            return;
        };
        let job = services.google();
        cx.spawn(async move |this, cx| {
            let google = job.await;
            let _ = this.update(cx, |this, cx| {
                // Offline keeps what was known rather than offering to connect again.
                if let Ok(google) = google
                    && this.google != google
                {
                    let connected = matches!(google, GoogleCalendar::Token(_));
                    this.google = google;
                    if connected {
                        this.sync.update(cx, |sync, cx| sync.schedule(cx));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Connecting Google happens in the browser: signing in again when the session predates
    /// calendar access, otherwise the account's Connect Google Calendar page.
    fn connect_google(&mut self, cx: &mut Context<Self>) {
        if self.google == GoogleCalendar::SignIn {
            if let Some(account) = cx.try_global::<crate::application_services::PlatformAccount>() {
                let job = account.sign_in();
                cx.spawn(async move |this, cx| {
                    let _ = job.await;
                    let _ = this.update(cx, |this, cx| this.refresh_google(cx));
                })
                .detach();
            }
            return;
        }
        if let Some(url) = self
            .services(cx)
            .and_then(|services| services.google_connect_url())
        {
            cx.open_url(url.as_str());
        }
    }

    fn refresh_outlook(&mut self, cx: &mut Context<Self>) {
        let Some(services) = self.services(cx) else {
            return;
        };
        let job = services.outlook();
        cx.spawn(async move |this, cx| {
            let outlook = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(outlook) = outlook
                    && this.outlook != outlook
                {
                    let connected = matches!(outlook, OutlookCalendar::Token(_));
                    this.outlook = outlook;
                    if connected {
                        this.sync.update(cx, |sync, cx| sync.schedule(cx));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Like Google: sign in again when the session predates calendar access, otherwise the
    /// account's Connect Outlook calendar page.
    fn connect_outlook(&mut self, cx: &mut Context<Self>) {
        if self.outlook == OutlookCalendar::SignIn {
            if let Some(account) = cx.try_global::<crate::application_services::PlatformAccount>() {
                let job = account.sign_in();
                cx.spawn(async move |this, cx| {
                    let _ = job.await;
                    let _ = this.update(cx, |this, cx| this.refresh_outlook(cx));
                })
                .detach();
            }
            return;
        }
        if let Some(url) = self
            .services(cx)
            .and_then(|services| services.outlook_connect_url())
        {
            cx.open_url(url.as_str());
        }
    }

    fn connected(&self, provider: Provider) -> bool {
        match provider {
            Provider::Apple => self.apple_access == AppleAccess::Authorized,
            Provider::Google => matches!(self.google, GoogleCalendar::Token(_)),
            Provider::Outlook => matches!(self.outlook, OutlookCalendar::Token(_)),
        }
    }

    fn replace(&mut self, calendars: Vec<CalendarRow>) {
        self.message.clear();
        self.pending.retain(|id, enabled| {
            calendars
                .iter()
                .any(|row| &row.id == id && row.enabled != *enabled)
        });
        self.calendars = calendars.into();
    }

    fn toggle_calendar(&mut self, row: &CalendarRow, cx: &mut Context<Self>) {
        let enabled = !self.pending.get(&row.id).copied().unwrap_or(row.enabled);
        self.pending.insert(row.id.clone(), enabled);
        cx.notify();
        let reply = set_enabled(&self.runtime, row.id.clone(), enabled);
        let id = row.id.clone();
        cx.spawn(async move |this, cx| {
            let result = async { reply?.receive().await }.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    // Events follow five seconds after the last toggle.
                    Ok(()) => this.sync.update(cx, |sync, cx| sync.schedule_debounced(cx)),
                    Err(error) => {
                        if this.pending.get(&id) == Some(&enabled) {
                            this.pending.remove(&id);
                        }
                        this.message = format!("Could not update the calendar: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Follows the stored setting while the panel is open, so the switch never saves against a
    /// stale base.
    fn load_meetings_only(&mut self, cancel: CancellationToken, cx: &mut Context<Self>) {
        let reply = settings::watch(&self.runtime);
        cx.spawn(async move |this, cx| {
            let Ok(mut watch) = async { reply?.receive().await }.await else {
                return;
            };
            while !cancel.is_cancelled() && watch.terminal_error().is_none() {
                let setting = settings::decode(&watch.snapshots.borrow_and_update().rows)
                    .ok()
                    .and_then(|mut snapshot| snapshot.remove(MEETINGS_ONLY));
                let updated = this.update(cx, |this, cx| {
                    this.meetings_only = setting;
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
                match select(
                    watch.snapshots.changed().boxed(),
                    cancel.cancelled().boxed(),
                )
                .await
                {
                    Either::Left((Ok(()), _)) => {}
                    _ => break,
                }
            }
            let _ = watch.unsubscribe().await;
        })
        .detach();
    }

    /// The calendar's item watch reads this setting, so it reloads on its own.
    fn toggle_meetings_only(&mut self, cx: &mut Context<Self>) {
        let Some(base) = self.meetings_only.clone() else {
            return;
        };
        let on = base.value.as_bool() != Some(false);
        let reply = settings::save(&self.runtime, MEETINGS_ONLY.into(), base, json!(!on));
        cx.spawn(async move |this, cx| {
            let result = async { reply?.receive().await }.await;
            let _ = this.update(cx, |this, cx| match result {
                // The watch alone sets the switch: written here too, a quick change elsewhere back
                // to the watch's last value would never reach it.
                Ok(_) => {
                    this.message.clear();
                    cx.notify();
                }
                // The watch puts the switch back to what is stored.
                Err(error) => {
                    tracing::warn!(%error, "meetings-only setting not saved");
                    this.message =
                        crate::i18n::t("Could not change this setting. Try again.", cx).into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn meetings_only_row(&self, colors: Theme, cx: &mut Context<Self>) -> gpui::Div {
        let title = crate::i18n::t_resolved("Show only meetings", cx);
        let on = self
            .meetings_only
            .as_ref()
            .is_none_or(|setting| setting.value.as_bool() != Some(false));
        let writable = self
            .meetings_only
            .as_ref()
            .is_some_and(|setting| setting.source != "Managed");
        div()
            .mt_4()
            .pt_3()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(crate::ui::theme::MEDIUM)
                            .child(title.text),
                    )
                    .child(
                        crate::product::controls::switch(
                            "calendar-meetings-only",
                            on,
                            writable,
                            &colors,
                            cx.listener(|this, _, _, cx| this.toggle_meetings_only(cx)),
                        )
                        .aria_label(title.text),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .line_height(px(16.))
                    .text_color(colors.muted_foreground)
                    .child(crate::i18n::t(
                        "Hide events without a call link or other people, like travel and holidays.",
                        cx,
                    )),
            )
    }

    fn refresh_calendars(&mut self, cx: &mut Context<Self>) {
        self.sync.update(cx, |sync, cx| {
            sync.cancel_debounced(cx);
            sync.schedule(cx);
        });
    }

    /// Denied access explains how to turn it on, otherwise
    /// the system asks.
    fn connect_apple(&mut self, cx: &mut Context<Self>) {
        if self.apple_pending {
            return;
        }
        let Some(services) = self.services(cx) else {
            cx.emit(CalendarSidebarEvent::Connect);
            return;
        };
        self.refresh_apple(cx);
        if self.apple_access == AppleAccess::Denied {
            self.permission_dialog = true;
            cx.notify();
            return;
        }
        self.apple_pending = true;
        cx.notify();
        let job = services.request_apple();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.apple_pending = false;
                this.refresh_apple(cx);
                if result.is_ok() {
                    this.sync.update(cx, |sync, cx| sync.schedule(cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn disconnect_apple(&mut self, cx: &mut Context<Self>) {
        let Some(services) = self.services(cx) else {
            return;
        };
        let job = services.disconnect_apple();
        self.refresh_apple(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.message = format!("Could not disconnect Apple Calendar: {error}");
                }
                this.sync.update(cx, |sync, cx| sync.schedule(cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn provider_menu(&self, cx: &App) -> Vec<MenuItem> {
        if self.apple_access == AppleAccess::Authorized {
            vec![
                MenuItem::new(crate::i18n::t("Reconnect", cx)).disabled(self.apple_pending),
                MenuItem::new(crate::i18n::t("Disconnect", cx)).disabled(self.apple_pending),
            ]
        } else {
            vec![]
        }
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        self.menu = None;
        if index == 0 {
            self.connect_apple(cx);
        } else {
            self.disconnect_apple(cx);
        }
        cx.notify();
    }

    fn click_provider(&mut self, provider: Provider, cx: &mut Context<Self>) {
        if !self.connected(provider) {
            match provider {
                Provider::Apple => self.connect_apple(cx),
                Provider::Google => self.connect_google(cx),
                Provider::Outlook => self.connect_outlook(cx),
            }
            return;
        }
        if !self.open.remove(&provider) {
            self.open.insert(provider);
        }
        cx.notify();
    }

    fn provider_icon(provider: Provider, colors: Theme) -> gpui::Div {
        let image = match provider {
            Provider::Apple | Provider::Outlook => svg()
                .path("editor/Calendar04Icon.svg")
                .size(px(15.))
                .text_color(colors.foreground)
                .into_any_element(),
            Provider::Google => svg()
                .path("editor/GoogleLogo.svg")
                .size(px(15.))
                .text_color(colors.foreground)
                .into_any_element(),
        };
        div()
            .size(px(20.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(image)
    }

    fn round_button(id: SharedString, colors: Theme) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .p_1()
            .rounded(radius::CONTROL)
            .flex_shrink_0()
            .cursor_pointer()
            .hover(move |style| style.bg(colors.accent))
    }

    fn open_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.menu = Some(position);
        cx.stop_propagation();
        cx.notify();
    }

    fn provider(&self, provider: Provider, colors: Theme, cx: &mut Context<Self>) -> gpui::Div {
        let needs_permission = !self.connected(provider);
        let open = !needs_permission && self.open.contains(&provider);
        // Google is disconnected from the account page, so only Apple has a menu here.
        let has_menu = provider == Provider::Apple && !self.provider_menu(cx).is_empty();
        let pending = provider == Provider::Apple && self.apple_pending;
        let group = SharedString::from(format!("calendar-provider-row:{}", provider.id()));
        let plus = |busy: bool| {
            if busy {
                spinner(16., colors.muted_foreground).into_any_element()
            } else {
                svg()
                    .path("workspace/PlusIcon.svg")
                    .size(px(16.))
                    .text_color(colors.muted_foreground)
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "calendar-provider:{}",
                        provider.id()
                    )))
                    .a11y_button(provider.name())
                    .when(!needs_permission, |row| row.aria_expanded(open))
                    .group(group.clone())
                    .mx(px(-12.))
                    .px_3()
                    .rounded(radius::CONTROL)
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .hover(move |style| style.bg(colors.accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.click_provider(provider, cx)))
                    .when(has_menu, |row| {
                        row.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.open_menu(event.position, cx)
                            }),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .py_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Self::provider_icon(provider, colors))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .line_height(px(20.))
                                    .font_weight(crate::ui::theme::MEDIUM)
                                    .text_color(colors.foreground)
                                    .child(provider.name()),
                            ),
                    )
                    .map(|row| {
                        if needs_permission {
                            let connect = crate::i18n::tf_resolved(
                                "Connect {0}",
                                &[("0", provider.name())],
                                cx,
                            );
                            row.child(
                                Self::round_button(
                                    SharedString::from(format!(
                                        "calendar-connect:{}",
                                        provider.id()
                                    )),
                                    colors,
                                )
                                .a11y_button(connect.0)
                                .a11y_language(connect.1)
                                .when(pending, |button| button.opacity(0.5))
                                .child(plus(pending))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        match provider {
                                            Provider::Apple => this.connect_apple(cx),
                                            Provider::Google => this.connect_google(cx),
                                            Provider::Outlook => this.connect_outlook(cx),
                                        }
                                    },
                                )),
                            )
                        } else if !has_menu {
                            row
                        } else {
                            let actions =
                                crate::i18n::t_resolved("Open calendar account actions", cx);
                            row.child(
                                Self::round_button(
                                    SharedString::from(format!("calendar-more:{}", provider.id())),
                                    colors,
                                )
                                .a11y_button(actions.text)
                                .a11y_language(actions.locale)
                                .invisible()
                                .group_hover(group.clone(), |style| style.visible())
                                .child(
                                    svg()
                                        .path("workspace/MoreHorizontalIcon.svg")
                                        .size(px(16.))
                                        .text_color(colors.muted_foreground),
                                )
                                .on_click(cx.listener(
                                    move |this, event: &gpui::ClickEvent, _, cx| {
                                        this.open_menu(event.position(), cx)
                                    },
                                )),
                            )
                        }
                    })
                    .when(!needs_permission, |row| {
                        row.child(
                            svg()
                                .path("workspace/ArrowRight01Icon.svg")
                                .size(px(16.))
                                .flex_shrink_0()
                                .text_color(colors.muted_foreground)
                                .when(open, |caret| {
                                    caret.with_transformation(Transformation::rotate(radians(
                                        std::f32::consts::FRAC_PI_2,
                                    )))
                                }),
                        )
                    }),
            )
            .when(open, |view| {
                view.child(self.provider_content(provider, colors, cx))
            })
    }

    fn provider_content(
        &self,
        provider: Provider,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let issues = self.sync.read(cx).sync_issues();
        let groups = groups_with_issues(provider, &self.calendars, &issues);
        div()
            .pb_3()
            .text_sm()
            .child(self.selection(provider, groups, colors, cx))
    }

    /// Calendars grouped by source, or the empty state with a refresh button.
    fn selection(
        &self,
        provider: Provider,
        groups: Vec<CalendarGroup>,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if groups.is_empty() {
            return div()
                .px_4()
                .py_6()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path("workspace/CalendarOffIcon.svg")
                        .size(px(24.))
                        .mb_2()
                        .text_color(colors.muted_foreground.opacity(0.7)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .line_height(px(16.))
                        .text_color(colors.muted_foreground)
                        .child(crate::i18n::t("No calendars found", cx))
                        .child({
                            let refresh = crate::i18n::t_resolved("Refresh calendars", cx);
                            div()
                                .id(SharedString::from(format!(
                                    "calendar-refresh:{}",
                                    provider.id()
                                )))
                                .a11y_button(refresh.text)
                                .a11y_language(refresh.locale)
                                .p_1()
                                .rounded(radius::CONTROL)
                                .cursor_pointer()
                                .hover(move |style| style.bg(colors.accent))
                                .child(
                                    svg()
                                        .path("workspace/RefreshIcon.svg")
                                        .size(px(12.))
                                        .text_color(colors.muted_foreground),
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.refresh_calendars(cx)))
                        }),
                );
        }
        let loading = self.sync.read(cx).status() == SyncStatus::Syncing;
        let multiple = groups.len() > 1;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(groups.into_iter().enumerate().map(|(index, group)| {
                let issue = group.issue;
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(issue.is_some() || multiple, |view| {
                        view.child(Self::group_header(provider, index, &group, colors))
                    })
                    .when_some(issue, |view, issue| {
                        let refresh = crate::i18n::t_resolved("Refresh calendars", cx);
                        view.child(
                            div()
                                .flex()
                                .items_start()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .line_height(px(16.))
                                        .text_color(colors.warning)
                                        .child(issue.message()),
                                )
                                .child(crate::i18n::locale_scope(
                                    SharedString::from(format!(
                                        "calendar-issue-refresh-locale:{}:{index}",
                                        provider.id()
                                    )),
                                    refresh.locale,
                                    div()
                                        .id(SharedString::from(format!(
                                            "calendar-issue-refresh:{}:{index}",
                                            provider.id()
                                        )))
                                        .a11y_button(refresh.text)
                                        .a11y_disabled(loading)
                                        .p_1()
                                        .rounded(radius::CONTROL)
                                        .flex_shrink_0()
                                        .when(loading, |button| button.opacity(0.5))
                                        .when(!loading, |button| {
                                            button
                                                .cursor_pointer()
                                                .hover(move |style| style.bg(colors.accent))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.refresh_calendars(cx)
                                                }))
                                        })
                                        .child(
                                            svg()
                                                .path("workspace/RefreshIcon.svg")
                                                .size(px(12.))
                                                .text_color(colors.muted_foreground),
                                        ),
                                )),
                        )
                    })
                    .children(
                        group
                            .calendars
                            .iter()
                            .map(|row| self.calendar_row(row, colors, cx)),
                    )
            }))
    }

    fn group_header(
        provider: Provider,
        index: usize,
        group: &CalendarGroup,
        colors: Theme,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(SharedString::from(format!(
                "calendar-group:{}:{index}",
                provider.id()
            )))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .py_1()
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .line_height(px(16.))
                    .font_weight(crate::ui::theme::MEDIUM)
                    .text_color(colors.muted_foreground)
                    .child(SharedString::from(group.source.clone())),
            )
    }

    fn calendar_row(
        &self,
        row: &CalendarRow,
        colors: Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let enabled = self.pending.get(&row.id).copied().unwrap_or(row.enabled);
        let color = calendar_color(&row.color, &colors);
        let target = row.clone();
        let row_name = if row.name.is_empty() {
            crate::i18n::t_shared("Untitled", cx)
        } else {
            SharedString::from(row.name.clone())
        };
        div()
            .id(SharedString::from(format!("calendar-toggle:{}", row.id)))
            .a11y_checkbox(row_name.clone(), enabled)
            .w_full()
            .py_1()
            .pr_2()
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_calendar(&target, cx)))
            .child(
                div()
                    .size(px(16.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(color)
                    .when(enabled, |check| {
                        check.bg(color).child(
                            svg()
                                .path("workspace/CheckIcon.svg")
                                .size(px(12.))
                                .text_color(colors.primary_foreground),
                        )
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .line_height(px(20.))
                    .text_color(colors.foreground)
                    .child(row_name),
            )
    }

    fn permission_dialog(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = theme(window);
        let title = crate::i18n::t_resolved("Apple Calendar access is off", cx);
        let body = crate::i18n::t(
            "Turn on Takeaway in System Settings → Privacy & Security → Calendars, then return here.",
            cx,
        );
        let cancel = crate::i18n::t_resolved("Cancel", cx);
        let open_settings = crate::i18n::t_resolved("Open settings", cx);
        let text = |weight: FontWeight, content: SharedString| {
            div()
                .w_full()
                .text_center()
                .text_size(px(13.))
                .font_weight(weight)
                .text_color(colors.foreground)
                .child(content)
        };
        modal(
            window,
            crate::i18n::locale_scope(
                "calendar-permission-dialog-locale",
                title.locale,
                glass_dialog(colors)
                    .a11y_dialog(title.text)
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.permission_dialog = false;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .child(
                                text(FontWeight::SEMIBOLD, SharedString::new_static(title.text))
                                    .line_height(px(20.)),
                            )
                            .child(
                                text(FontWeight::NORMAL, SharedString::new_static(body))
                                    .line_height(px(13. * 1.36)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                dialog_button(
                                    "dialog-cancel",
                                    crate::i18n::t("Cancel", cx),
                                    false,
                                    colors,
                                )
                                .a11y_language(cancel.locale)
                                .flex_1()
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.permission_dialog = false;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                dialog_button(
                                    "dialog-open-settings",
                                    crate::i18n::t("Open settings", cx),
                                    false,
                                    colors,
                                )
                                .a11y_language(open_settings.locale)
                                .flex_1()
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.permission_dialog = false;
                                        if let Some(services) = this.services(cx)
                                            && let Err(error) = services.open_apple_settings()
                                        {
                                            this.message = error.to_string();
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            )
            .into_any_element(),
        )
    }
}

fn apple_authorized() -> bool {
    #[cfg(target_os = "macos")]
    {
        takeaway_apple_calendar::Handle::authorization_status()
            == takeaway_apple_calendar::CalendarAuthStatus::Authorized
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// The spinner.
fn spinner(size: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path("chat/LoaderCircleIcon.svg")
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
        .with_animation(
            "calendar-sidebar-spinner",
            Animation::new(Duration::from_secs(1)).repeat(),
            |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
        )
}

impl Drop for CalendarSidebar {
    fn drop(&mut self) {
        self.watch_cancel.cancel();
    }
}

impl Render for CalendarSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let menu = self.menu.map(|position| {
            context_menu(
                "calendar-sidebar-menu",
                position,
                self.provider_menu(cx),
                colors,
                cx.listener(|this, index: &usize, _, cx| this.choose(*index, cx)),
                cx.listener(|this, _: &(), _, cx| {
                    this.menu = None;
                    cx.notify();
                }),
            )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .pb_2()
            .child(
                crate::zoom::top_bar(div(), cx)
                    .flex_shrink_0()
                    .flex()
                    .items_start()
                    .pr_1()
                    .pl(crate::zoom::window_controls_gutter(cx))
                    .pt(crate::zoom::window_controls_top(cx))
                    .child({
                        let go_home = crate::i18n::t_resolved("Go home", cx);
                        div()
                            .id("calendar-back")
                            .a11y_button(go_home.text)
                            .a11y_language(go_home.locale)
                            .group("calendar-back")
                            .size(px(28.))
                            .rounded(radius::CONTROL)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(colors.accent))
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(CalendarSidebarEvent::Back)),
                            )
                            .child(
                                svg()
                                    .path("workspace/ArrowLeft02Icon.svg")
                                    .size(px(16.))
                                    .text_color(colors.muted_foreground)
                                    .group_hover("calendar-back", move |style| {
                                        style.text_color(colors.foreground)
                                    }),
                            )
                    })
                    .child(crate::zoom::drag_space()),
            )
            .child(
                div()
                    .id("calendar-providers")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .children(
                        Provider::visible()
                            .iter()
                            .filter(|provider| match provider {
                                Provider::Google => self.google != GoogleCalendar::Unavailable,
                                Provider::Outlook => self.outlook != OutlookCalendar::Unavailable,
                                Provider::Apple => true,
                            })
                            .map(|provider| self.provider(*provider, colors, cx)),
                    )
                    .when(!self.message.is_empty(), |view| {
                        view.child(
                            div()
                                .pt_2()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(self.message.clone()),
                        )
                    })
                    .child(self.meetings_only_row(colors, cx)),
            )
            .children(menu)
            .when(self.permission_dialog, |view| {
                view.child(self.permission_dialog(window, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlook_is_listed_only_while_its_flag_is_on() {
        assert!(!Provider::visible().contains(&Provider::Outlook));
        assert!(!Provider::listed(false).contains(&Provider::Outlook));
        assert!(Provider::listed(true).contains(&Provider::Outlook));
        assert!(Provider::listed(false).contains(&Provider::Google));
    }

    fn row(id: &str, provider: &str, source: &str, connection: &str) -> CalendarRow {
        CalendarRow {
            id: id.into(),
            name: id.into(),
            enabled: true,
            provider: provider.into(),
            source: source.into(),
            color: "#888".into(),
            connection: connection.into(),
        }
    }

    #[test]
    fn apple_groups_by_source_with_subscriptions_last() {
        let rows = [
            row("holidays", "apple", SUBSCRIBED, ""),
            row("work", "apple", "iCloud", ""),
            row("local", "apple", "", ""),
            row("other", "other", "me@example.com", "c1"),
        ];
        let sources = groups(Provider::Apple, &rows)
            .into_iter()
            .map(|group| group.source)
            .collect::<Vec<_>>();
        assert_eq!(
            sources.iter().map(|source| &**source).collect::<Vec<_>>(),
            ["iCloud", "Apple Calendar", SUBSCRIBED]
        );
    }

    #[test]
    fn a_sync_issue_shows_on_the_first_group_or_on_its_own() {
        let issues = BTreeMap::from([("apple:apple".into(), CalendarSyncIssue::SyncFailed)]);
        let rows = [
            row("holidays", "apple", SUBSCRIBED, "apple"),
            row("work", "apple", "iCloud", "apple"),
        ];
        let with_calendars = groups_with_issues(Provider::Apple, &rows, &issues);
        assert_eq!(
            with_calendars
                .iter()
                .map(|group| (&*group.source, group.issue))
                .collect::<Vec<_>>(),
            [
                ("iCloud", Some(CalendarSyncIssue::SyncFailed)),
                (SUBSCRIBED, None),
            ]
        );
        let alone = groups_with_issues(Provider::Apple, &[], &issues);
        assert_eq!(alone.len(), 1);
        assert_eq!(&*alone[0].source, "Apple Calendar");
        assert_eq!(alone[0].issue, Some(CalendarSyncIssue::SyncFailed));
    }

    #[test]
    fn show_only_meetings_switch_saves_the_setting() {
        use gpui::Role;

        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("calendar_meetings_only.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let view_runtime = runtime.clone();
        let window = crate::ui::a11y::TestA11yWindow::open(
            gpui::size(px(300.), px(600.)),
            |cx| cx.set_global(crate::i18n::LocaleState::new("en")),
            move |_, cx| {
                let sync = cx.new(|_| CalendarSync::new());
                let mut view = CalendarSidebar::new(view_runtime, sync, cx);
                view.load_meetings_only(CancellationToken::new(), cx);
                view
            },
        );
        let settle = |on: bool| {
            for _ in 0..12_000 {
                window.platform.dispatcher.run_until_parked();
                if window.update_view(|view, _, _| {
                    view.meetings_only
                        .as_ref()
                        .is_some_and(|setting| setting.value == json!(on))
                }) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("the switch did not settle on {on}");
        };
        let stored = || {
            let runtime = runtime.clone();
            futures::executor::block_on(
                runtime
                    .submit(|services| async move {
                        services
                            .executor
                            .execute(
                                "SELECT value_json FROM app_settings WHERE id = 'calendar_meetings_only'"
                                    .into(),
                                vec![],
                            )
                            .await
                            .map_err(|error| desktop_runtime::ServiceError::Failed(error.to_string().into()))
                    })
                    .unwrap()
                    .receive(),
            )
            .unwrap()
            .first()
            .and_then(|row| row["value_json"].as_str().map(str::to_owned))
        };

        // On by default, with nothing stored.
        settle(true);
        assert_eq!(stored(), None);
        let switch = window
            .draw_tree()
            .find(Role::Switch, "Show only meetings")
            .id;
        window.press(switch);
        settle(false);
        assert_eq!(stored().as_deref(), Some("false"));
        let switch = window
            .draw_tree()
            .find(Role::Switch, "Show only meetings")
            .id;
        window.press(switch);
        settle(true);
        assert_eq!(stored().as_deref(), Some("true"));

        // A change made elsewhere reaches the open switch.
        let changed = runtime.clone();
        futures::executor::block_on(
            changed
                .submit(|services| async move {
                    services
                        .executor
                        .execute(
                            "UPDATE app_settings SET value_json = 'false' WHERE id = 'calendar_meetings_only'"
                                .into(),
                            vec![],
                        )
                        .await
                        .map_err(|error| desktop_runtime::ServiceError::Failed(error.to_string().into()))
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        settle(false);

        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
