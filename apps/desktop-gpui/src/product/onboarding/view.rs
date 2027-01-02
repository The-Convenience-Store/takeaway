//! The onboarding step flow and what each step does.
//! `sections` renders the screen.

use std::{collections::HashSet, sync::Arc, time::Duration};

use desktop_runtime::{CancellationToken, RuntimeHandle, ServiceError};
use gpui::{Context, EventEmitter, Global, ScrollHandle, Subscription, Window};

use super::{
    Access, Permission, PermissionAction, Step, TrialPhase, continue_delay, next,
    permission_action, permissions_complete, steps,
};
use crate::{
    contracts::ProductEvent,
    product::{
        local::{PERMISSION_ALLOWED, PERMISSION_NOT_REQUIRED},
        services::{
            Action, Mutation, Operation, Outcome, ProductServices, Request, Scope, Surface,
        },
        settings,
    },
    workspace::calendar_sidebar::{self, CalendarRow},
};

mod sections;

const SCROLL_DELAY: Duration = Duration::from_millis(70);

/// Everything the sections render. Live onboarding fills it from the product services; a
/// [`OnboardingPreview`] supplies it directly.
/// Restarts at once. Nothing can be unsaved during onboarding, and a restart that waits on the
/// quit drain shuts the runtime down before macOS cancels the quit, which leaves the app open
/// with services that no longer answer.
fn restart_now(cx: &mut gpui::App) {
    crate::platform::terminate::drained();
    cx.restart();
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub microphone: Access,
    pub system_audio: Access,
    pub accessibility: Access,
    pub calendar: Access,
    pub pending: Option<Permission>,
    pub signed_in: bool,
    pub skipped_login: bool,
    pub skipped_calendar: bool,
    pub signing_in: bool,
    pub trial: Option<TrialPhase>,
    pub enabled_calendars: usize,
    /// The calendars connected accounts discovered, which start out disabled.
    pub calendars: Vec<CalendarRow>,
    pub troubleshooting: bool,
    /// Google's or Outlook's connect page was opened in the browser.
    pub connect_opened: bool,
    /// The account offers Outlook calendars in this environment.
    pub outlook_offered: bool,
    /// Google calendars are switched off in this environment.
    pub google_off: bool,
    /// System Settings was opened for system audio. macOS only reports that grant to a fresh
    /// process, so the row offers a restart instead.
    pub system_audio_restart: bool,
    pub finishing: bool,
    pub finish_failed: bool,
    /// Share both error reports and usage data. Off until the person ticks the setup box.
    pub share_error_reports_and_usage: bool,
}

/// Seeded onboarding for headless captures and tests. While this global is set, onboarding
/// renders it and never touches permissions, accounts, storage or audio.
#[derive(Clone, Default)]
pub struct OnboardingPreview {
    pub step: Option<Step>,
    pub state: State,
}

impl Global for OnboardingPreview {}

pub struct OnboardingView {
    services: Arc<dyn ProductServices>,
    runtime: RuntimeHandle,
    steps: &'static [Step],
    macos: bool,
    current: Step,
    permissions_continued: bool,
    state: State,
    live: bool,
    account_id: Option<Arc<str>>,
    trial_generation: u64,
    /// Grants asked for this session. The native check cannot tell "never asked" from
    /// "denied", so a refused request is what marks a grant denied.
    requested: HashSet<Permission>,
    /// The quit-and-reopen prompt for system audio was shown.
    restart_offered: bool,
    /// The (i) fine print under the open step's reason is showing.
    show_detail: bool,
    /// The (i) beside the Google calendar line on the sign-in step is open.
    show_signin_info: bool,
    troubleshooting_actions: bool,
    /// Set by "Connect Apple Calendar": the calendars found next are turned on and the step
    /// moves on, so connecting is one click. Settings → Calendar changes the choice later.
    calendar_auto: bool,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ProductEvent> for OnboardingView {}

impl OnboardingView {
    /// `sign_in_only` shows the account step alone, for a finished onboarding that is signed out.
    pub fn new(
        services: Arc<dyn ProductServices>,
        runtime: RuntimeHandle,
        sign_in_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let steps = if sign_in_only {
            &[Step::Login]
        } else {
            steps(cfg!(target_os = "macos"))
        };
        let live = !cx.has_global::<OnboardingPreview>();
        let mut this = Self {
            services,
            runtime,
            steps,
            macos: cfg!(target_os = "macos"),
            current: steps[0],
            permissions_continued: false,
            state: State::default(),
            live,
            account_id: None,
            trial_generation: 0,
            requested: HashSet::new(),
            restart_offered: false,
            show_detail: false,
            show_signin_info: false,
            troubleshooting_actions: false,
            calendar_auto: false,
            scroll: ScrollHandle::new(),
            _subscriptions: Vec::new(),
        };
        if live {
            // The sign-in step shown after onboarding isn't part of the onboarding funnel.
            if !sign_in_only {
                Self::track_step_event("onboarding_step_viewed", this.current);
            }
            this._subscriptions
                .push(cx.observe_window_activation(window, |this, window, cx| {
                    // Grants are made in System Settings while the app is in the background.
                    // The native check opens capture devices, so only the steps showing grants
                    // re-check instead of polling.
                    if window.is_window_active()
                        && matches!(this.current, Step::Permissions | Step::Calendar)
                    {
                        this.refresh_permissions(cx);
                        this.refresh_calendars(cx);
                        // Back from System Settings: macOS tells only a new process about a
                        // system audio grant, so offer to quit and reopen once.
                        if this.state.system_audio_restart
                            && this.state.system_audio != Access::Authorized
                            && !this.restart_offered
                        {
                            this.restart_offered = true;
                            let t = |msgid| crate::i18n::t(msgid, cx);
                            let answer = window.prompt(
                                gpui::PromptLevel::Info,
                                t("Takeaway needs to reopen"),
                                Some(t(
                                    "Reopen Takeaway to start recording system audio. You'll come back to this step.",
                                )),
                                &[
                                    gpui::PromptButton::ok(t("Quit & Reopen")),
                                    gpui::PromptButton::cancel(t("Later")),
                                ],
                                cx,
                            );
                            cx.spawn(async move |_, cx| {
                                if answer.await == Ok(0) {
                                    cx.update(restart_now);
                                }
                            })
                            .detach();
                        }
                    }
                }));
            // The platform sign-in publishes the app-wide account.
            this._subscriptions
                .push(cx.observe_global::<crate::product::account::Account>(
                    Self::platform_account_changed,
                ));
            this.platform_account_changed(cx);
            this.refresh_permissions(cx);
            this.refresh_calendars(cx);
            this.after_change(cx);
        } else {
            this.preview(cx);
            this._subscriptions
                .push(cx.observe_global::<OnboardingPreview>(|this, cx| this.preview(cx)));
        }
        this
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        let preview = cx.global::<OnboardingPreview>().clone();
        self.state = preview.state;
        if let Some(step) = preview.step {
            self.current = step;
        }
        cx.notify();
    }

    fn request(&self) -> Request {
        Request {
            scope: Scope {
                account_id: self.account_id.clone(),
                ..Scope::default()
            },
            generation: 0,
            cancel: CancellationToken::new(),
        }
    }

    fn perform(
        &self,
        surface: Surface,
        action: Action,
        target: Option<&str>,
        fields: &[(&str, &str)],
    ) -> futures::future::BoxFuture<'static, desktop_runtime::Result<Outcome>> {
        self.services
            .perform(surface, self.request(), mutation(action, target, fields))
    }

    fn step_id(step: Step) -> &'static str {
        match step {
            Step::Permissions => "permissions",
            Step::Login => "login",
            Step::Calendar => "calendar",
            Step::Final => "final",
        }
    }

    fn access_status(access: Access) -> &'static str {
        match access {
            Access::Authorized => "authorized",
            Access::Denied => "denied",
            Access::NeverRequested => "neverRequested",
        }
    }

    fn track_step_event(event: &'static str, step: Step) {
        crate::telemetry::track(
            event,
            &[
                ("step", serde_json::json!(Self::step_id(step))),
                ("platform", serde_json::json!(std::env::consts::OS)),
            ],
        );
    }

    /// Whether the calendar step has a button to show on this system.
    fn calendar_to_connect(&self, macos: bool) -> bool {
        // Apple Calendar is the Mac's own. The others need an account that offers them.
        macos || (self.state.signed_in && (!self.state.google_off || self.state.outlook_offered))
    }

    fn step_next(&mut self, cx: &mut Context<Self>) {
        let Some(mut step) = next(self.steps, self.current) else {
            return;
        };
        if step == Step::Calendar
            && !self.calendar_to_connect(self.macos)
            && let Some(after) = next(self.steps, step)
        {
            self.state.skipped_calendar = true;
            step = after;
        }
        self.go_to(step, cx);
    }

    fn advance(&mut self, cx: &mut Context<Self>) {
        if self.live {
            Self::track_step_event("onboarding_step_completed", self.current);
        }
        self.step_next(cx);
    }

    fn go_to(&mut self, step: Step, cx: &mut Context<Self>) {
        if self.current != step {
            self.trial_generation += 1;
        }
        self.current = step;
        if self.live {
            Self::track_step_event("onboarding_step_viewed", step);
        }
        self.after_change(cx);
        // An account that was already signed in when this step was reached still moves on.
        self.schedule_continue(cx);
        // Bring the new section to the top once its content has laid out.
        let index = self
            .steps
            .iter()
            .position(|candidate| *candidate == step)
            .unwrap_or(0);
        let scroll = self.scroll.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SCROLL_DELAY).await;
            let _ = this.update(cx, |_, cx| {
                scroll.scroll_to_top_of_item(index);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Steps that move on by themselves: granted permissions and a signed-in account.
    fn after_change(&mut self, cx: &mut Context<Self>) {
        if !self.live {
            return;
        }
        if self.current == Step::Permissions
            && !self.permissions_continued
            && permissions_complete(
                self.state.microphone,
                self.state.system_audio,
                self.state.accessibility,
            )
        {
            self.permissions_continued = true;
            self.advance(cx);
        }
    }

    fn skip(&mut self, cx: &mut Context<Self>) {
        if self.current == Step::Login && crate::product::account::required(cx) {
            return;
        }
        if self.live {
            if self.current == Step::Login {
                crate::telemetry::track("onboarding_login_skipped", &[]);
            }
            Self::track_step_event("onboarding_step_skipped", self.current);
        }
        if self.current == Step::Login && !self.state.signed_in {
            self.state.skipped_login = true;
        }
        if self.current == Step::Calendar {
            self.state.skipped_calendar = true;
        }
        self.step_next(cx);
    }

    fn fail(&mut self, error: ServiceError, cx: &mut Context<Self>) {
        cx.emit(ProductEvent::Failed(error));
        cx.notify();
    }

    fn refresh_permissions(&mut self, cx: &mut Context<Self>) {
        if !self.live || !cfg!(target_os = "macos") {
            return;
        }
        let load = self.services.load(Surface::Permissions, self.request());
        cx.spawn(async move |this, cx| {
            let result = load.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(panel) => {
                    for row in panel.rows.iter() {
                        let Some(permission) = [
                            Permission::Microphone,
                            Permission::SystemAudio,
                            Permission::Accessibility,
                            Permission::Calendar,
                        ]
                        .into_iter()
                        .find(|permission| permission.id() == &*row.id) else {
                            continue;
                        };
                        let access = if [PERMISSION_ALLOWED, PERMISSION_NOT_REQUIRED]
                            .contains(&&*row.detail)
                        {
                            Access::Authorized
                        } else if this.requested.contains(&permission) {
                            Access::Denied
                        } else {
                            Access::NeverRequested
                        };
                        let prev = *this.access_mut(permission);
                        *this.access_mut(permission) = access;
                        if prev != access && this.requested.contains(&permission) {
                            crate::telemetry::track(
                                "permission_resolved",
                                &[
                                    ("permission", serde_json::json!(permission.id())),
                                    ("status", serde_json::json!(Self::access_status(access))),
                                    ("entry_point", serde_json::json!("onboarding")),
                                ],
                            );
                        }
                    }
                    this.after_change(cx);
                    cx.notify();
                }
                Err(error) => this.fail(error, cx),
            });
        })
        .detach();
    }

    fn access_mut(&mut self, permission: Permission) -> &mut Access {
        match permission {
            Permission::Microphone => &mut self.state.microphone,
            Permission::SystemAudio => &mut self.state.system_audio,
            Permission::Accessibility => &mut self.state.accessibility,
            Permission::Calendar => &mut self.state.calendar,
        }
    }

    fn act_on_permission(&mut self, permission: Permission, cx: &mut Context<Self>) {
        let access = *self.access_mut(permission);
        if !self.live || self.state.pending.is_some() || access == Access::Authorized {
            return;
        }
        let action = match permission_action(permission, access, cfg!(target_os = "macos")) {
            PermissionAction::Request => Action::RequestPermission,
            PermissionAction::OpenSettings => Action::OpenPermissionSettings,
        };
        let action_name = match action {
            Action::RequestPermission => "request",
            _ => "open_settings",
        };
        crate::telemetry::track(
            "permission_requested",
            &[
                ("permission", serde_json::json!(permission.id())),
                (
                    "previous_status",
                    serde_json::json!(Self::access_status(access)),
                ),
                ("entry_point", serde_json::json!("onboarding")),
                ("action", serde_json::json!(action_name)),
            ],
        );
        if permission == Permission::SystemAudio && action == Action::OpenPermissionSettings {
            self.state.system_audio_restart = true;
        }
        self.requested.insert(permission);
        self.state.pending = Some(permission);
        let job = self.perform(
            Surface::Permissions,
            action.clone(),
            Some(permission.id()),
            &[],
        );
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.state.pending = None;
                // A refused request is reported as an error; only a failure to open
                // System Settings is unexpected.
                if let Err(error) = result
                    && action == Action::OpenPermissionSettings
                {
                    this.fail(error, cx);
                }
                this.refresh_permissions(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Platform sign-in: the trial starts with the account, so the step shows the plan and
    /// moves on.
    fn platform_account_changed(&mut self, cx: &mut Context<Self>) {
        let account = crate::product::account::current(cx);
        let id = account.user.as_ref().map(|user| user.id.clone());
        if self.account_id == id {
            return;
        }
        let phase = id
            .as_ref()
            .map(|_| TrialPhase::of(&account, crate::product::account::now()));
        self.apply_account(id, phase, cx);
    }

    fn apply_account(
        &mut self,
        id: Option<Arc<str>>,
        phase: Option<TrialPhase>,
        cx: &mut Context<Self>,
    ) {
        self.trial_generation += 1;
        self.account_id = id.clone();
        self.state.signed_in = id.is_some();
        self.state.outlook_offered = false;
        self.state.google_off = false;
        if self.state.signed_in {
            self.check_calendars(cx);
        }
        self.state.trial = phase;
        cx.notify();
        self.schedule_continue(cx);
    }

    /// Moves the sign-in step on once the plan has been on screen long enough, for plans that need
    /// no click. Called when an account arrives and when the step is reached, so an account that
    /// signed in earlier (from the Keychain, while permissions were still being asked for) is
    /// treated the same as one that signs in on the step. A change of account or step cancels a
    /// wait that is still pending, and only one wait can move the step on.
    fn schedule_continue(&mut self, cx: &mut Context<Self>) {
        let Some(delay) = continue_delay(self.current, self.state.trial.as_ref()) else {
            return;
        };
        let generation = self.trial_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.trial_generation == generation && this.current == Step::Login {
                    this.advance(cx);
                }
            });
        })
        .detach();
    }

    /// Opens the page that adds a work or school email and moves on.
    fn grow_trial(&mut self, cx: &mut Context<Self>) {
        if self.live {
            crate::product::account::grow_trial(cx);
        }
        self.advance(cx);
    }

    /// Opens checkout in the browser and moves on.
    fn checkout(&mut self, cx: &mut Context<Self>) {
        if !self.live {
            return;
        }
        crate::product::account::open_checkout(cx);
        self.advance(cx);
    }

    pub(super) fn sign_in(&mut self, cx: &mut Context<Self>) {
        self.sign_in_with(None, cx)
    }

    pub(super) fn sign_in_with(&mut self, provider: Option<&'static str>, cx: &mut Context<Self>) {
        // A click while waiting reopens the sign-in page, e.g. after its tab was closed.
        if !self.live {
            return;
        }
        // A reopen returns at once; the first click's job still owns the waiting state.
        let reopen = self.state.signing_in;
        if !reopen {
            crate::telemetry::track(
                "auth_started",
                &[
                    ("entry_point", serde_json::json!("desktop_onboarding")),
                    ("method", serde_json::json!("browser_handoff")),
                ],
            );
        }
        self.state.signing_in = true;
        let job = self.perform(Surface::Account, Action::SignIn, provider, &[]);
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if reopen {
                    if let Err(error) = result {
                        this.fail(error, cx);
                    }
                    return;
                }
                this.state.signing_in = false;
                if let Err(error) = result {
                    if !matches!(error, ServiceError::Cancelled) {
                        crate::telemetry::track(
                            "auth_failed",
                            &[
                                ("entry_point", serde_json::json!("desktop_onboarding")),
                                ("method", serde_json::json!("browser_handoff")),
                                ("failure_stage", serde_json::json!("open_browser")),
                            ],
                        );
                    }
                    this.fail(error, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_calendars(&mut self, cx: &mut Context<Self>) {
        if !self.live {
            return;
        }
        let reply = self
            .runtime
            .read(CancellationToken::new(), |services| async move {
                services
                    .executor
                    .execute(calendar_sidebar::CALENDAR_QUERY.into(), vec![])
                    .await
                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
            });
        cx.spawn(async move |this, cx| {
            let result = async { reply?.receive().await }.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(rows) => {
                    let calendars = calendar_sidebar::rows(&rows);
                    this.state.enabled_calendars =
                        calendars.iter().filter(|row| row.enabled).count();
                    this.state.calendars = calendars;
                    // A calendar just connected: turn on the ones meetings live in. After
                    // Google or Outlook, stay on the step so another account can be added too.
                    if (this.calendar_auto || this.state.connect_opened)
                        && this.current == Step::Calendar
                    {
                        for row in this
                            .state
                            .calendars
                            .iter_mut()
                            .filter(|row| !row.enabled && meeting_calendar(row))
                        {
                            row.enabled = true;
                            if let Ok(reply) =
                                calendar_sidebar::set_enabled(&this.runtime, row.id.clone(), true)
                            {
                                cx.spawn(async move |_, _| {
                                    let _ = reply.receive().await;
                                })
                                .detach();
                            }
                        }
                        this.state.enabled_calendars = this
                            .state
                            .calendars
                            .iter()
                            .filter(|row| row.enabled)
                            .count();
                        // Apple Calendar is one click: once its calendars are on, move on.
                        if this.calendar_auto && this.state.enabled_calendars > 0 {
                            this.calendar_auto = false;
                            this.advance(cx);
                        }
                    }
                    cx.notify();
                }
                Err(error) => this.fail(error, cx),
            });
        })
        .detach();
    }

    /// Opens Google's connect page; the calendars sync once the browser comes back.
    pub(super) fn connect_google(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = cx
            .try_global::<crate::application_services::PlatformAccount>()
            .and_then(|account| account.platform.google_connect_url().ok())
        {
            cx.open_url(url.as_str());
            self.state.connect_opened = true;
            cx.notify();
        }
    }

    /// Opens Outlook's connect page, the same way.
    pub(super) fn connect_outlook(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = cx
            .try_global::<crate::application_services::PlatformAccount>()
            .and_then(|account| account.platform.outlook_connect_url().ok())
        {
            cx.open_url(url.as_str());
            self.state.connect_opened = true;
            cx.notify();
        }
    }

    /// Outlook is off in some environments, so its button waits for the account to offer it.
    /// Google hides its button only once the account says it's off.
    fn check_calendars(&mut self, cx: &mut Context<Self>) {
        let Some((outlook, google)) = cx
            .try_global::<crate::application_services::PlatformAccount>()
            .map(|account| (account.outlook(), account.google()))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let (outlook, google) = futures::join!(outlook, google);
            let offered = !matches!(
                outlook,
                Ok(crate::product::platform::OutlookCalendar::Unavailable) | Err(_)
            );
            let google_off = matches!(
                google,
                Ok(crate::product::platform::GoogleCalendar::Unavailable)
            );
            let _ = this.update(cx, |this, cx| {
                this.state.outlook_offered = offered;
                this.state.google_off = google_off;
                cx.notify();
            });
        })
        .detach();
    }

    fn connect_apple(&mut self, cx: &mut Context<Self>) {
        if !self.live || self.state.pending.is_some() {
            return;
        }
        if self.state.calendar == Access::Authorized {
            let job = self.perform(
                Surface::Permissions,
                Action::OpenPermissionSettings,
                Some(Permission::Calendar.id()),
                &[],
            );
            cx.spawn(async move |this, cx| {
                if let Err(error) = job.await {
                    let _ = this.update(cx, |this, cx| this.fail(error, cx));
                }
            })
            .detach();
            return;
        }
        self.state.troubleshooting = true;
        self.request_calendar(cx);
    }

    fn request_calendar(&mut self, cx: &mut Context<Self>) {
        self.requested.insert(Permission::Calendar);
        self.calendar_auto = true;
        self.state.pending = Some(Permission::Calendar);
        let job = self.perform(
            Surface::Calendar,
            Action::ConnectCalendar,
            Some("apple"),
            &[],
        );
        cx.spawn(async move |this, cx| {
            let _ = job.await;
            let _ = this.update(cx, |this, cx| {
                this.state.pending = None;
                this.refresh_permissions(cx);
                this.refresh_calendars(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_calendar_settings(&mut self, cx: &mut Context<Self>) {
        if !self.live {
            return;
        }
        let job = self.perform(
            Surface::Permissions,
            Action::OpenPermissionSettings,
            Some(Permission::Calendar.id()),
            &[],
        );
        cx.spawn(async move |this, cx| {
            if let Err(error) = job.await {
                let _ = this.update(cx, |this, cx| this.fail(error, cx));
            }
        })
        .detach();
    }

    /// Mark onboarding done and land on Home, where the next meetings and Record are.
    fn finish(&mut self, cx: &mut Context<Self>) {
        if !self.live || self.state.finishing {
            return;
        }
        self.state.finishing = true;
        self.state.finish_failed = false;
        let runtime = self.runtime.clone();
        let share = self.state.share_error_reports_and_usage;
        let can_share = crate::telemetry::can_share_usage();
        let job = self.perform(Surface::Onboarding, Action::CompleteOnboarding, None, &[]);
        cx.spawn(async move |this, cx| {
            let result = complete_onboarding(&runtime, share, can_share, job).await;
            let _ = this.update(cx, |this, cx| {
                this.state.finishing = false;
                match result {
                    Ok(Outcome::OpenSession(_)) => {
                        Self::track_step_event("onboarding_step_completed", Step::Final);
                        crate::telemetry::track("onboarding_completed", &[]);
                        cx.emit(ProductEvent::NavigateWorkspace)
                    }
                    _ => this.state.finish_failed = true,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

/// Saves the ticked setup box's choice without ever blocking the final step.
async fn complete_onboarding(
    runtime: &RuntimeHandle,
    share: bool,
    can_share: bool,
    job: impl std::future::Future<Output = Result<Outcome, ServiceError>>,
) -> Result<Outcome, ServiceError> {
    if share
        && can_share
        && let Err(error) = save_consent_choice(runtime).await
    {
        tracing::warn!(%error, "could not save consent choice");
    }
    job.await
}

/// Stores the ticked setup box's choice in both non-managed consent settings.
async fn save_consent_choice(runtime: &RuntimeHandle) -> Result<(), ServiceError> {
    let watch = settings::watch(runtime)?.receive().await?;
    let rows = watch.snapshots.borrow().rows.clone();
    let _ = watch.unsubscribe().await;
    let snapshot = settings::decode(&rows)?;
    for key in ["telemetry_consent", "crash_reporting_consent"] {
        let base = snapshot
            .get(key)
            .cloned()
            .ok_or_else(|| ServiceError::Failed("Missing consent setting".into()))?;
        if base.source == "Managed" {
            continue;
        }
        settings::save(runtime, key.to_owned(), base, serde_json::Value::Bool(true))?
            .receive()
            .await?;
    }
    Ok(())
}

fn mutation(action: Action, target: Option<&str>, fields: &[(&str, &str)]) -> Mutation {
    Mutation {
        operation: Operation {
            id: format!("onboarding-{action:?}").into(),
            label: "".into(),
            action,
            target_id: target.map(Into::into),
            disabled_reason: None,
            confirmation: None,
        },
        fields: fields
            .iter()
            .map(|(key, value)| (Arc::from(*key), Arc::from(*value)))
            .collect(),
    }
}

/// Calendars people hold meetings in. Birthdays and subscribed calendars such as public
/// holidays stay off until turned on in the calendar sidebar.
// shortcut: matches EventKit's English source names, add the calendar type to the rows
// once another language shows these turned on.
fn meeting_calendar(row: &calendar_sidebar::CalendarRow) -> bool {
    !matches!(&*row.source, "Other" | "Subscribed Calendars" | "Holidays")
        && !row.name.to_lowercase().contains("birthday")
        && !row.name.to_lowercase().contains("holiday")
}

#[cfg(test)]
mod meeting_calendar_tests {
    use super::*;

    fn row(name: &str, source: &str) -> calendar_sidebar::CalendarRow {
        calendar_sidebar::CalendarRow {
            id: name.into(),
            name: name.into(),
            enabled: false,
            provider: "apple".into(),
            source: source.into(),
            color: "".into(),
            connection: "".into(),
        }
    }

    #[test]
    fn birthdays_and_holidays_stay_off() {
        assert!(meeting_calendar(&row("Work", "iCloud")));
        assert!(meeting_calendar(&row("me@example.com", "Google")));
        assert!(!meeting_calendar(&row("Birthdays", "Other")));
        assert!(!meeting_calendar(&row(
            "India Holidays",
            "Subscribed Calendars"
        )));
        assert!(!meeting_calendar(&row(
            "Holidays in India",
            "me@example.com"
        )));
    }
}

#[cfg(test)]
mod consent_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;
    use crate::product::{
        services::{Mutation, Outcome, Panel, ProductServices, Request, Scope, Surface},
        settings,
    };
    use desktop_runtime::{Profile, SessionId};
    use futures::executor::block_on;
    use gpui::{TestAppContext, VisualTestContext};

    async fn saved_consents(runtime: &RuntimeHandle) -> settings::Snapshot {
        let watch = settings::watch(runtime).unwrap().receive().await.unwrap();
        let rows = watch.snapshots.borrow().rows.clone();
        let _ = watch.unsubscribe().await;
        settings::decode(&rows).unwrap()
    }

    struct FinishServices {
        completed: Arc<AtomicBool>,
    }

    impl ProductServices for FinishServices {
        fn load(
            &self,
            _: Surface,
            _: Request,
        ) -> futures::future::BoxFuture<'static, desktop_runtime::Result<Panel>> {
            Box::pin(async {
                Ok(Panel {
                    scope: Scope::default(),
                    status: "".into(),
                    rows: Arc::from([]),
                    fields: Arc::from([]),
                    operations: Arc::from([]),
                    permissions_ready: true,
                })
            })
        }

        fn perform(
            &self,
            surface: Surface,
            _: Request,
            mutation: Mutation,
        ) -> futures::future::BoxFuture<'static, desktop_runtime::Result<Outcome>> {
            let completed = self.completed.clone();
            Box::pin(async move {
                if surface == Surface::Onboarding
                    && mutation.operation.action == Action::CompleteOnboarding
                {
                    completed.store(true, Ordering::SeqCst);
                    Ok(Outcome::OpenSession(SessionId("opened".into())))
                } else {
                    Ok(Outcome::Refresh)
                }
            })
        }
    }

    fn live_onboarding(
        cx: &mut TestAppContext,
        runtime: RuntimeHandle,
        completed: Arc<AtomicBool>,
    ) -> (gpui::Entity<OnboardingView>, &mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            crate::ui::theme::UiFonts::init(cx);
            cx.set_global(crate::i18n::LocaleState::new("en"));
        });
        cx.add_window_view(move |window, cx| {
            OnboardingView::new(
                Arc::new(FinishServices { completed }),
                runtime,
                false,
                window,
                cx,
            )
        })
    }

    fn finish_and_wait(
        view: &gpui::Entity<OnboardingView>,
        completed: &AtomicBool,
        share: bool,
        cx: &mut VisualTestContext,
    ) {
        view.update(cx, |view, cx| {
            view.current = Step::Final;
            view.state.share_error_reports_and_usage = share;
            view.finish(cx);
        });
        let start = std::time::Instant::now();
        while !completed.load(Ordering::SeqCst) {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            assert!(
                start.elapsed() < std::time::Duration::from_secs(10),
                "finish did not open Takeaway"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cx.run_until_parked();
    }

    #[test]
    fn ticked_consent_saves_both_settings_and_skips_managed_ones() {
        block_on(async {
            let directory = tempfile::tempdir().unwrap();
            std::fs::write(
                directory.path().join("managed_settings.json"),
                br#"{"schema_version":1,"settings":{"crash_reporting_consent":false}}"#,
            )
            .unwrap();
            let (runtime, ready) = RuntimeHandle::start(Profile {
                database: directory.path().join("consents.sqlite"),
            })
            .unwrap();
            ready.receive().await.unwrap();
            save_consent_choice(&runtime).await.unwrap();
            let saved = saved_consents(&runtime).await;
            assert_eq!(saved["telemetry_consent"].value, serde_json::json!(true));
            assert_eq!(saved["telemetry_consent"].source, "Device");
            assert_eq!(
                saved["crash_reporting_consent"].value,
                serde_json::json!(false)
            );
            assert_eq!(saved["crash_reporting_consent"].source, "Managed");
            runtime.shutdown().await.unwrap();
        });
    }

    #[gpui::test]
    fn unticked_setup_consent_writes_nothing_and_opens_takeaway(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("unticked.sqlite"),
        })
        .unwrap();
        block_on(ready.receive()).unwrap();
        let completed = Arc::new(AtomicBool::new(false));
        let (view, cx) = live_onboarding(cx, runtime.clone(), completed.clone());
        finish_and_wait(&view, &completed, false, cx);
        let snapshot = block_on(saved_consents(&runtime));
        assert_eq!(snapshot["telemetry_consent"].source, "Default");
        assert_eq!(snapshot["crash_reporting_consent"].source, "Default");
        assert!(
            !view.read_with(cx, |view, _| view.state.finish_failed),
            "unticked setup still opened Takeaway"
        );
        block_on(runtime.shutdown()).unwrap();
    }

    fn opened() -> Outcome {
        Outcome::OpenSession(SessionId("opened".into()))
    }

    #[test]
    fn managed_consent_is_skipped_and_save_still_opens_takeaway() {
        block_on(async {
            let directory = tempfile::tempdir().unwrap();
            std::fs::write(
                directory.path().join("managed_settings.json"),
                br#"{"schema_version":1,"settings":{"crash_reporting_consent":false}}"#,
            )
            .unwrap();
            let (runtime, ready) = RuntimeHandle::start(Profile {
                database: directory.path().join("managed.sqlite"),
            })
            .unwrap();
            ready.receive().await.unwrap();
            let result = complete_onboarding(&runtime, true, true, async { Ok(opened()) }).await;
            assert!(matches!(result, Ok(Outcome::OpenSession(_))));
            let snapshot = saved_consents(&runtime).await;
            assert_eq!(snapshot["telemetry_consent"].value, serde_json::json!(true));
            assert_eq!(snapshot["telemetry_consent"].source, "Device");
            assert_eq!(
                snapshot["crash_reporting_consent"].source, "Managed",
                "the managed consent is not overwritten"
            );
            runtime.shutdown().await.unwrap();
        });
    }

    #[test]
    fn failed_consent_save_still_opens_takeaway() {
        block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let (runtime, ready) = RuntimeHandle::start(Profile {
                database: directory.path().join("failed-save.sqlite"),
            })
            .unwrap();
            ready.receive().await.unwrap();
            runtime.shutdown().await.unwrap();
            let result = complete_onboarding(&runtime, true, true, async { Ok(opened()) }).await;
            assert!(
                matches!(result, Ok(Outcome::OpenSession(_))),
                "a failed consent save does not block Takeaway"
            );
        });
    }

    #[test]
    fn unticked_or_keyless_setup_consent_writes_nothing() {
        block_on(async {
            for (share, can_share) in [(false, true), (true, false)] {
                let directory = tempfile::tempdir().unwrap();
                let (runtime, ready) = RuntimeHandle::start(Profile {
                    database: directory.path().join("no-write.sqlite"),
                })
                .unwrap();
                ready.receive().await.unwrap();
                let result =
                    complete_onboarding(&runtime, share, can_share, async { Ok(opened()) }).await;
                assert!(matches!(result, Ok(Outcome::OpenSession(_))));
                let snapshot = saved_consents(&runtime).await;
                assert_eq!(snapshot["telemetry_consent"].source, "Default");
                assert_eq!(snapshot["crash_reporting_consent"].source, "Default");
                runtime.shutdown().await.unwrap();
            }
        });
    }
}

/// The sign-in step moves on by itself for a plan that needs no click, however the account got
/// there: signed in before the step was reached (from the Keychain, while permissions were still
/// being asked for), or signed in on the step.
#[cfg(test)]
mod continue_tests {
    use std::time::Duration;

    use super::*;
    use crate::product::account::NoTrial;

    fn open_view(
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<OnboardingView>,
        &mut gpui::VisualTestContext,
        tempfile::TempDir,
        RuntimeHandle,
    ) {
        open_view_with(
            cx,
            Arc::new(crate::product::services::UnavailableServices),
            None,
        )
    }

    /// A launch: fresh data, `services` answering the permission check, and the account the app
    /// already holds when the setup is built (`None` for a signed-out app).
    fn open_view_with(
        cx: &mut gpui::TestAppContext,
        services: Arc<dyn ProductServices>,
        account: Option<crate::product::account::Account>,
    ) -> (
        gpui::Entity<OnboardingView>,
        &mut gpui::VisualTestContext,
        tempfile::TempDir,
        RuntimeHandle,
    ) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("onboarding.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        cx.update(|cx| {
            crate::ui::theme::UiFonts::init(cx);
            cx.set_global(crate::i18n::LocaleState::new("en"));
            cx.set_global(account.unwrap_or_default());
        });
        let nav_runtime = runtime.clone();
        let (view, cx) = cx.add_window_view(move |window, cx| {
            OnboardingView::new(services, nav_runtime, false, window, cx)
        });
        (view, cx, directory, runtime)
    }

    /// Every permission already granted, as for a person who set them up on an earlier launch.
    struct GrantedPermissions;

    impl ProductServices for GrantedPermissions {
        fn load(
            &self,
            surface: Surface,
            _: Request,
        ) -> futures::future::BoxFuture<
            'static,
            desktop_runtime::Result<crate::product::services::Panel>,
        > {
            Box::pin(async move {
                if surface != Surface::Permissions {
                    return Err(ServiceError::Unsupported("not in this test".into()));
                }
                let rows: Vec<_> = ["microphone", "system_audio", "accessibility", "calendar"]
                    .into_iter()
                    .map(|id| crate::product::services::Row {
                        id: id.into(),
                        title: id.into(),
                        detail: PERMISSION_ALLOWED.into(),
                    })
                    .collect();
                Ok(crate::product::services::Panel {
                    scope: Scope::default(),
                    status: "".into(),
                    rows: rows.into(),
                    fields: Arc::from([]),
                    operations: Arc::from([]),
                    permissions_ready: true,
                })
            })
        }

        fn perform(
            &self,
            surface: Surface,
            _: Request,
            _: Mutation,
        ) -> futures::future::BoxFuture<'static, desktop_runtime::Result<Outcome>> {
            Box::pin(
                async move { Err(ServiceError::Unsupported(surface.missing_service().into())) },
            )
        }
    }

    /// A signed-in account with a paid plan, as the platform reports it.
    fn paid_account() -> crate::product::account::Account {
        use crate::product::account::{Account, Claims, User};
        Account {
            user: Some(User {
                id: "acct".into(),
                email: None,
                created_at: None,
            }),
            claims: Some(Claims {
                plan: "medium".into(),
                status: "active".into(),
                remaining: [("transcription".to_owned(), 100.0)].into(),
                ..Claims::default()
            }),
            stored_sign_in: true,
        }
    }

    fn settle(cx: &mut gpui::VisualTestContext, wait: Duration) {
        cx.executor().advance_clock(wait);
        cx.run_until_parked();
    }

    fn current(view: &gpui::Entity<OnboardingView>, cx: &mut gpui::VisualTestContext) -> Step {
        view.read_with(cx, |view, _| view.current)
    }

    fn sign_in(
        view: &gpui::Entity<OnboardingView>,
        cx: &mut gpui::VisualTestContext,
        phase: TrialPhase,
    ) {
        view.update(cx, |view, cx| {
            view.apply_account(Some("acct".into()), Some(phase), cx)
        });
    }

    fn reach_login(view: &gpui::Entity<OnboardingView>, cx: &mut gpui::VisualTestContext) {
        view.update(cx, |view, cx| view.go_to(Step::Login, cx));
        assert_eq!(current(view, cx), Step::Login);
    }

    #[gpui::test]
    fn signed_in_before_the_step_is_reached_still_moves_on(cx: &mut gpui::TestAppContext) {
        for (phase, delay) in [
            (TrialPhase::AlreadyPaid, 1500),
            (TrialPhase::Started { days: Some(7) }, 2500),
            (TrialPhase::NotEligible, 0),
        ] {
            let (view, cx, _directory, runtime) = open_view(cx);
            // The account arrives while permissions are still being asked for, and the wait that
            // starts then must not be what moves the step later.
            assert_eq!(current(&view, cx), Step::Permissions);
            sign_in(&view, cx, phase.clone());
            settle(cx, Duration::from_secs(10));
            assert_eq!(current(&view, cx), Step::Permissions, "{phase:?}");
            reach_login(&view, cx);
            if delay > 0 {
                settle(cx, Duration::from_millis(delay - 1));
                assert_eq!(current(&view, cx), Step::Login, "{phase:?} too early");
            }
            settle(cx, Duration::from_millis(2));
            assert_eq!(current(&view, cx), Step::Calendar, "{phase:?}");
            futures::executor::block_on(runtime.shutdown()).unwrap();
        }
    }

    #[gpui::test]
    fn a_calendar_step_with_nothing_to_connect_is_passed_over(cx: &mut gpui::TestAppContext) {
        let (view, cx, _directory, _runtime) = open_view(cx);
        view.update(cx, |view, cx| {
            // Windows, signed out: no Apple Calendar, and no account to offer another.
            view.macos = false;
            view.steps = steps(false);
            let at = view
                .steps
                .iter()
                .position(|step| *step == Step::Calendar)
                .unwrap();
            let (before, after) = (view.steps[at - 1], view.steps[at + 1]);
            view.go_to(before, cx);
            view.step_next(cx);
            assert_eq!(view.current, after);
            assert!(view.state.skipped_calendar);
            // The Mac always has Apple Calendar to offer, and an account offers Google.
            assert!(view.calendar_to_connect(true));
            view.state.signed_in = true;
            assert!(view.calendar_to_connect(false));
            view.state.google_off = true;
            assert!(!view.calendar_to_connect(false));
            view.state.outlook_offered = true;
            assert!(view.calendar_to_connect(false));
        });
    }

    #[gpui::test]
    fn a_skipped_calendar_step_says_so(cx: &mut gpui::TestAppContext) {
        let (view, cx, _directory, runtime) = open_view(cx);
        // A calendar read still on its way would put the count below back to none.
        futures::executor::block_on(runtime.shutdown()).unwrap();
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.go_to(Step::Calendar, cx);
            view.skip(cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("onboarding-skipped-Calendar").is_some());
        assert!(cx.debug_bounds("onboarding-tick-Calendar").is_none());
        view.update(cx, |view, cx| {
            view.state.enabled_calendars = 1;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("onboarding-skipped-Calendar").is_none());
        assert!(cx.debug_bounds("onboarding-tick-Calendar").is_some());
    }

    #[gpui::test]
    fn plans_that_need_a_click_wait_for_it(cx: &mut gpui::TestAppContext) {
        for phase in [
            TrialPhase::Small,
            TrialPhase::NoTrial(NoTrial::Used),
            TrialPhase::NoTrial(NoTrial::Disposable),
            TrialPhase::Checkout,
        ] {
            let (view, cx, _directory, runtime) = open_view(cx);
            sign_in(&view, cx, phase.clone());
            reach_login(&view, cx);
            settle(cx, Duration::from_secs(30));
            assert_eq!(current(&view, cx), Step::Login, "{phase:?}");
            futures::executor::block_on(runtime.shutdown()).unwrap();
        }
    }

    #[gpui::test]
    fn signing_in_on_the_step_moves_on_exactly_once(cx: &mut gpui::TestAppContext) {
        let (view, cx, _directory, runtime) = open_view(cx);
        reach_login(&view, cx);
        settle(cx, Duration::from_secs(5));
        assert_eq!(current(&view, cx), Step::Login, "signed out waits");
        sign_in(&view, cx, TrialPhase::AlreadyPaid);
        // Reaching the step again, or the same account arriving again, adds no second advance.
        reach_login(&view, cx);
        view.update(cx, |view, cx| view.schedule_continue(cx));
        settle(cx, Duration::from_secs(10));
        assert_eq!(current(&view, cx), Step::Calendar);
        settle(cx, Duration::from_secs(30));
        assert_eq!(current(&view, cx), Step::Calendar, "no second advance");
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[gpui::test]
    fn a_new_account_cancels_the_wait_of_the_old_one(cx: &mut gpui::TestAppContext) {
        let (view, cx, _directory, runtime) = open_view(cx);
        reach_login(&view, cx);
        sign_in(&view, cx, TrialPhase::Started { days: Some(7) });
        settle(cx, Duration::from_millis(1000));
        // The person signs out again before the wait ends: nothing moves on.
        view.update(cx, |view, cx| view.apply_account(None, None, cx));
        settle(cx, Duration::from_secs(10));
        assert_eq!(current(&view, cx), Step::Login);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    /// The owner's case: already signed in with a paid plan, setup starts again with empty data
    /// (a fresh download), and every permission is already granted. The real launch path, with no
    /// call into the steps, has to reach the end of the account step and leave it.
    #[gpui::test]
    fn an_already_signed_in_paid_account_gets_through_a_fresh_setup(cx: &mut gpui::TestAppContext) {
        let (view, cx, _directory, runtime) =
            open_view_with(cx, Arc::new(GrantedPermissions), Some(paid_account()));
        cx.run_until_parked();
        assert_eq!(current(&view, cx), Step::Login, "permissions are granted");
        settle(cx, Duration::from_millis(1600));
        assert_eq!(current(&view, cx), Step::Calendar);
        settle(cx, Duration::from_secs(30));
        assert_eq!(current(&view, cx), Step::Calendar, "no second advance");
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    /// A paid customer signs in, reaches the calendar step and quits before finishing. Nothing
    /// about the step is kept, so the next launch starts from the permissions again with the
    /// account already there, and must get as far as the first time did.
    #[gpui::test]
    fn quitting_at_the_calendar_step_and_reopening_gets_through_again(
        cx: &mut gpui::TestAppContext,
    ) {
        for launch in ["first launch", "after quitting at the calendar step"] {
            let (view, cx, _directory, runtime) =
                open_view_with(cx, Arc::new(GrantedPermissions), Some(paid_account()));
            cx.run_until_parked();
            settle(cx, Duration::from_millis(1600));
            assert_eq!(current(&view, cx), Step::Calendar, "{launch}");
            futures::executor::block_on(runtime.shutdown()).unwrap();
        }
    }

    /// The other order on a launch: permissions are granted and the step is reached first, and
    /// the account finishes loading while the account step is already showing.
    #[gpui::test]
    fn an_account_that_loads_after_the_step_is_reached_moves_on(cx: &mut gpui::TestAppContext) {
        let (view, cx, _directory, runtime) =
            open_view_with(cx, Arc::new(GrantedPermissions), None);
        cx.run_until_parked();
        assert_eq!(current(&view, cx), Step::Login);
        settle(cx, Duration::from_secs(5));
        assert_eq!(current(&view, cx), Step::Login, "signed out waits");
        cx.update(|_, cx| cx.set_global(paid_account()));
        cx.run_until_parked();
        settle(cx, Duration::from_millis(1600));
        assert_eq!(current(&view, cx), Step::Calendar);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
