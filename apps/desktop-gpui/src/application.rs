pub mod about;
pub(crate) mod automation;
mod chrome;
mod crash_prompt;
pub(crate) mod lifecycle;
pub mod lock;
mod meeting_schedule;
mod note_windows;
mod notifications;
mod recording_bar;
mod release_notes;
pub(crate) mod retry;
mod startup;
pub mod toasts;

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use desktop_runtime::{DocumentSnapshot, Reply, RuntimeHandle, ServiceError, SessionId};
use futures::{StreamExt, future::BoxFuture};
use gpui::{
    App, AppContext, Context, Entity, Focusable, Render, Subscription, Window, div, prelude::*, px,
};

use crate::ui::a11y::Accessible;
use crate::{
    application_services::{Effects, HostCommand, NativeServices},
    contracts::{
        EditorEvent, EditorInit, LaneContext, MeetingEvent, MeetingIntent, ProductEvent,
        ProductRoute, WorkspaceEvent,
    },
    editor::{EditorPane, menu::EditorRequest},
    meeting::{
        MeetingPane, MeetingServices,
        capture::{CaptureService, Phase},
        host::{self, MeetingHost},
        playback::{self, Playback},
        recovery, retention,
    },
    product::{OpenWorkspaceSection, ProductPane, host::NativeHost},
    runtime_bridge,
    ui::theme::theme,
    workspace::{NoteEvent, WorkspaceAction, WorkspaceView, navigation::Route, pins},
};

struct ProfileStorage {
    root: PathBuf,
    vault: PathBuf,
}

impl takeaway_storage::StorageRuntime for ProfileStorage {
    fn global_base(&self) -> Result<PathBuf, takeaway_storage::Error> {
        Ok(self.root.clone())
    }

    fn vault_base(&self) -> Result<PathBuf, takeaway_storage::Error> {
        Ok(self.vault.clone())
    }
}

struct PendingProduct {
    route: ProductRoute,
    workspace_route: Route,
    settings_section: Option<String>,
}

pub struct ApplicationView {
    runtime: RuntimeHandle,
    window: gpui::AnyWindowHandle,
    focus: gpui::FocusHandle,
    restore_focus: Option<gpui::FocusHandle>,
    pre_gate_focus: Option<gpui::FocusHandle>,
    gate_active: bool,
    #[cfg(test)]
    force_window_chrome: bool,
    notifications: notifications::Notifications,
    schedule: meeting_schedule::MeetingSchedule,
    preferences_task: Option<gpui::Task<()>>,
    chrome: chrome::Chrome,
    workspace: Entity<WorkspaceView>,
    editor: Option<Entity<EditorPane>>,
    meeting: Option<Entity<MeetingPane>>,
    meeting_host: MeetingHost,
    main_window_active: bool,
    /// Re-reads the plan every 30 s while the window has focus and Billing or the plan card shows.
    plan_on_screen: Option<gpui::Task<()>>,
    floating_pinned_session: Option<SessionId>,
    automation: Entity<crate::meeting::automation::MeetingAutomation>,
    dictation: Option<Entity<crate::dictation::Dictation>>,
    _recording_shortcut: Entity<crate::recording_shortcut::RecordingShortcut>,
    product: Option<Entity<ProductPane>>,
    pending_product: Option<PendingProduct>,
    /// The onboarding flag was read, so a signed-out official build may show its sign-in step.
    onboarding_checked: bool,
    startup_error: Option<String>,
    trial_dialogs: Entity<crate::product::trial::TrialDialogs>,
    services: Option<MeetingServices>,
    native: Option<NativeServices>,
    editor_vault: PathBuf,
    writers_paused: bool,
    #[cfg(test)]
    host_effects: Arc<Effects>,
    background_cancel: desktop_runtime::CancellationToken,
    lifecycle: lifecycle::Lifecycle,
    toasts: Entity<toasts::Toasts>,
    meeting_open: bool,
    capture_session: Option<SessionId>,
    closing: bool,
    /// Quit asked whether to stop the recording and waits for the answer.
    quit_confirming: bool,
    drain_timed_out: bool,
    drained: bool,
    subscriptions: Vec<Subscription>,
    editor_subscriptions: Vec<Subscription>,
    meeting_subscription: Option<Subscription>,
    product_subscriptions: Vec<Subscription>,
    pins_revision: Option<pins::Revision>,
    pins_saving: bool,
    pins_pending: Option<Arc<[Route]>>,
    note_windows:
        std::collections::HashMap<SessionId, gpui::WindowHandle<crate::note_window::NoteWindow>>,
    note_subscriptions: std::collections::HashMap<SessionId, Vec<Subscription>>,
}

impl ApplicationView {
    pub fn native_ready(&self) -> bool {
        self.native.is_some()
    }

    pub fn workspace(&self) -> &Entity<WorkspaceView> {
        &self.workspace
    }

    pub fn trial_dialogs(&self) -> &Entity<crate::product::trial::TrialDialogs> {
        &self.trial_dialogs
    }

    pub fn new(
        runtime: RuntimeHandle,
        ready: Reply<()>,
        storage: crate::launch::Storage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let profile = storage.root.clone();
        crate::meeting::hooks::install_consent_prompts(cx, &storage.vault());
        if storage.channel.is_some() {
            cx.set_global(lifecycle::ChannelRun);
        }
        // Installed first: the note and transcript views read the live meeting from it.
        let meeting_host = MeetingHost::install(cx);
        let toasts = toasts::install(cx);
        let live = meeting_host.live().clone();
        let automation = cx.new(|cx| {
            crate::meeting::automation::MeetingAutomation::new(
                runtime.clone(),
                profile.join("reminders.json"),
                window,
                cx,
            )
        });
        let workspace = cx.new(|cx| {
            WorkspaceView::new(
                LaneContext {
                    runtime: runtime.clone(),
                },
                ready,
                window,
                cx,
            )
        });
        // Created here so uploads exist before any note asks for them.
        let _ = crate::meeting::upload::Uploads::global(cx);
        let summary_jobs = crate::workspace::SummaryJobs::global(cx);
        summary_jobs.update(cx, |jobs, cx| jobs.follow_uploads(runtime.clone(), cx));
        crate::meeting::recording_import::start(runtime.clone(), cx);
        let mut subscriptions = vec![
            cx.observe(&live, |this, _, cx| this.live_changed(cx)),
            cx.subscribe(&summary_jobs, |this, _, event, cx| {
                if let crate::workspace::SummaryEvent::Completed { session, title, .. } = event {
                    this.summary_completed(session.clone(), title, cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                if this.main_window_active != active {
                    this.main_window_active = active;
                    if active {
                        this.floating_pinned_session = None;
                        // A plan bought on the website shows on return: at once if on screen.
                        let within = if this.plan_shown(cx) {
                            std::time::Duration::ZERO
                        } else {
                            std::time::Duration::from_secs(300)
                        };
                        reread_plan(within, cx);
                        crate::product::account::watch_plan_on_return(cx);
                        this.plan_on_screen = Some(Self::poll_plan_on_screen(cx));
                    } else {
                        this.plan_on_screen = None;
                    }
                    if !active && let Some(product) = &this.product {
                        product.update(cx, |product, cx| product.cancel_shortcut_capture(cx));
                    }
                    this.sync_floating_bar(cx);
                }
            }),
            cx.on_focus_lost(window, |this, window, cx| {
                if this.closing || this.writers_paused {
                    this.focus.focus(window, cx);
                } else if this.product.is_none() && !startup::is_active(cx) && !lock::is_gated(cx) {
                    cx.focus_view(&this.workspace, window);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&workspace, window, |this, _, event, window, cx| {
                this.workspace_event(event, window, cx)
            }),
            cx.observe(&workspace, |this, workspace, cx| {
                if let Some(pending) = &this.pending_product
                    && workspace.read(cx).current_route() != pending.workspace_route
                {
                    this.pending_product = None;
                }
            }),
            cx.subscribe(&workspace, |this, _, event, cx| match event {
                WorkspaceAction::SidebarChanged => cx.notify(),
                WorkspaceAction::NewNoteWindow => this.open_note_window(None, cx),
                WorkspaceAction::OpenNoteWindow(id) => this.open_note_window(Some(id.clone()), cx),
                WorkspaceAction::PinnedChanged(routes) => this.save_pins(routes.clone(), cx),
                WorkspaceAction::OpenFloatingPanel => {
                    this.floating_pinned_session = this
                        .meeting_host
                        .live()
                        .read(cx)
                        .current()
                        .filter(|live| live.mode == crate::meeting::live::SessionMode::Active)
                        .map(|live| live.session.clone());
                    this.sync_floating_bar(cx);
                    this.meeting_host.show_floating(cx);
                }
            }),
            // Plan-gated surfaces read the account while rendering.
            cx.observe_global::<crate::product::account::Account>(|this, cx| {
                this.follow_account_gate(cx);
                cx.notify()
            }),
            cx.subscribe_in(
                &automation,
                window,
                |this, _, request: &crate::meeting::automation::Request, window, cx| {
                    this.automation_request(request, window, cx)
                },
            ),
            cx.subscribe(&automation, |this, _, observed, cx| {
                this.meeting_observed(observed, cx)
            }),
        ];
        subscriptions.push(lock::install(&runtime, window, cx));
        startup::install(&runtime, cx);
        subscriptions.push(cx.observe_global::<startup::StartupGate>(|_, cx| cx.notify()));
        let recording_shortcut =
            crate::recording_shortcut::RecordingShortcut::install(runtime.clone(), cx);
        let dictation = match crate::dictation::Dictation::install(runtime.clone(), cx) {
            Ok(dictation) => {
                subscriptions.push(cx.subscribe(&dictation, |this, _, failed, cx| {
                    let crate::dictation::DictationFailed(message) = failed;
                    this.status(message, cx)
                }));
                Some(dictation)
            }
            Err(error) => {
                tracing::warn!(%error, "dictation is unavailable");
                None
            }
        };
        crate::product::settings::apply_stored_preferences(&runtime, cx);
        let pins_runtime = runtime.clone();
        cx.spawn(async move |this, cx| {
            let mut state = pins_runtime.state();
            loop {
                if matches!(
                    *state.borrow_and_update(),
                    desktop_runtime::RuntimeState::Ready
                ) {
                    break;
                }
                if matches!(*state.borrow(), desktop_runtime::RuntimeState::Closed(_)) {
                    return;
                }
                if state.changed().await.is_err() {
                    return;
                }
            }
            let result = match pins::load(&pins_runtime) {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok((revision, routes)) => {
                    this.pins_revision = Some(revision);
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.restore_pinned(&routes, cx);
                        workspace.set_pin_persistence(true);
                    });
                }
                Err(error) => this.status(&error.to_string(), cx),
            });
            let _ = this.update(cx, |_, cx| {
                release_notes::open_after_update(pins_runtime.clone(), cx)
            });
            if let Ok(window) = this.read_with(cx, |this, _| this.window) {
                crash_prompt::offer(window, pins_runtime.clone(), cx).await;
            }
        })
        .detach();
        let startup_runtime = runtime.clone();
        let editor_vault = storage.vault();
        let tray_settings = lifecycle::TraySettings(profile.join("tray.json"));
        let (effects, mut commands) = Effects::channel(runtime.clone());
        #[cfg(test)]
        let host_effects = effects.clone();
        let host = NativeHost::install(cx);
        if let Some(mut terminates) = crate::platform::terminate::install() {
            cx.spawn(async move |this, cx| {
                while terminates.next().await.is_some() {
                    if this
                        .update(cx, |this, cx| this.quit_for_system(cx))
                        .is_err()
                    {
                        crate::platform::terminate::reply(true);
                    }
                }
            })
            .detach();
        }
        cx.spawn(async move |this, cx| {
            while let Some(command) = commands.next().await {
                match command {
                    HostCommand::Flush(reply) => {
                        let result = match this.update(cx, |this, cx| this.flush_drafts(cx)) {
                            Ok(flush) => flush.await,
                            Err(_) => Err(ServiceError::Closed),
                        };
                        let _ = reply.send(result);
                    }
                    HostCommand::Pause(reply) => {
                        let result = match this.update(cx, |this, cx| this.pause_writers(cx)) {
                            Ok(flush) => flush.await,
                            Err(_) => Err(ServiceError::Closed),
                        };
                        // A pause that could not drain must not leave the app read-only.
                        if result.is_err() {
                            let _ = this.update(cx, |this, cx| {
                                if this.writers_paused {
                                    this.resume_writers(cx);
                                }
                            });
                        }
                        let _ = reply.send(result);
                    }
                    HostCommand::Resume(reply) => {
                        let result = this
                            .update(cx, |this, cx| {
                                this.resume_writers(cx);
                            })
                            .map_err(|_| ServiceError::Closed);
                        let _ = reply.send(result);
                    }
                    HostCommand::Relaunch(reply) => {
                        crate::platform::windows::request_restart(
                            crate::platform::windows::Restart::App,
                        );
                        let _ = reply.send(Ok(()));
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                        let _ = this.update(cx, |this, cx| this.request_quit(cx));
                    }
                }
            }
        })
        .detach();
        let vault = editor_vault.clone();
        let startup = cx.background_executor().spawn(async move {
            let mut state = startup_runtime.state();
            loop {
                match state.borrow_and_update().clone() {
                    desktop_runtime::RuntimeState::Ready => break,
                    desktop_runtime::RuntimeState::Closed(result) => {
                        return result.and(Err(ServiceError::Closed));
                    }
                    _ => {}
                }
                state.changed().await.map_err(|_| ServiceError::Closed)?;
            }
            if let Ok(reply) = crate::product::settings::watch(&startup_runtime)
                && let Ok(watch) = reply.receive().await
            {
                let snapshot =
                    crate::product::settings::decode(&watch.snapshots.borrow().rows).ok();
                let _ = watch.unsubscribe().await;
                if let Some(snapshot) = snapshot {
                    crate::telemetry::apply_consent(&snapshot);
                    crate::telemetry::sync_settings_properties(&snapshot);
                }
            }
            crate::telemetry::track("app_started", &[]);
            crate::telemetry::track("app_opened", &[]);
            crate::telemetry::track_first_open_if_needed();
            let native =
                NativeServices::new(startup_runtime.clone(), storage, effects.clone(), host)
                    .await?;
            let storage = Arc::new(ProfileStorage {
                root: profile,
                vault: vault.clone(),
            });
            let audio_vault = vault.clone();
            let recovery_runtime = startup_runtime.clone();
            let resolver = native.providers.recovery_resolver();
            let inspect_runtime = startup_runtime.clone();
            let inspect_vault = vault.clone();
            let markers = match startup_runtime.service(move |_| async move {
                recovery::inspect_startup(
                    &inspect_runtime,
                    &inspect_vault,
                    &retention::Activities::default(),
                )
                .await
            }) {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            // Spawn CaptureService after startup recovery inspects SQLite retention markers so
            // RootActor's startup janitor cannot race ahead of recovery.
            let capture = CaptureService::spawn(
                startup_runtime.clone(),
                Arc::new(takeaway_audio_actual::ActualAudio),
                storage,
                native.providers.start_resolver(),
            )?;
            let services = MeetingServices {
                capture,
                playback: Playback::spawn()?,
                vault: audio_vault,
            };
            effects.attach(&services);
            // Transcribing what interrupted captures left can take minutes, so it runs beside
            // capture instead of holding up the first recording.
            let activities = services.capture.activities.clone();
            let recovery = markers.and_then(|markers| {
                startup_runtime.service(move |_| async move {
                    recovery::recover_startup_rows(
                        &recovery_runtime,
                        vault,
                        activities,
                        resolver,
                        markers,
                    )
                    .await
                })
            });
            let capture = services.capture.clone();
            let ai = native
                .providers
                .ai_services(Arc::new(move |session| capture.is_active(session)))?;
            Ok((services, native, ai, recovery))
        });
        cx.spawn(async move |this, cx| {
            let result = startup.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok((services, native, ai, recovery)) => {
                    cx.set_global(services.clone());
                    cx.set_global(ai);
                    cx.set_global(native.providers.clone());
                    crate::product::local::developers_view::install(&native.local, cx);
                    if cx.has_global::<lifecycle::ChannelRun>() {
                        let tools = native.local.developers.clone();
                        cx.background_executor()
                            .spawn(async move {
                                if let Err(error) = tools.refresh_after_update() {
                                    tracing::warn!(%error, "agent tools were not refreshed");
                                }
                            })
                            .detach();
                    }
                    this.subscriptions
                        .push(crate::product::providers::configure_when_paid(
                            native.providers.clone(),
                            cx,
                        ));
                    if let Some(dictation) = &this.dictation {
                        let voice = dictation.read(cx).voice(native.providers.clone());
                        cx.set_global(voice);
                    }
                    let vault = services.vault.clone();
                    this.start_retention(vault.clone(), services.capture.activities.clone(), cx);
                    this.services = Some(services);
                    let calendar = crate::workspace::calendar_accounts::HostCalendarAccounts::new(
                        this.runtime.clone(),
                        native.local.clone(),
                    );
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_calendar_accounts(Some(Arc::new(calendar)), cx)
                    });
                    if let Some(account) = native.account.clone() {
                        this.watch_platform(account, cx);
                    }
                    cx.set_global(crate::product::local::models::SpeechModelControls {
                        models: native.local.models.clone(),
                        runtime: native.local.runtime.clone(),
                    });
                    this.native = Some(native);
                    // Events that queued while services started run now, not on the 1 s fallback.
                    crate::platform::wake::wake();
                    if let Some(pending) = this.pending_product.take()
                        && this.workspace.read(cx).current_route() == pending.workspace_route
                    {
                        let window = this.window;
                        let view = cx.entity().downgrade();
                        let route = pending.route;
                        let expected = pending.workspace_route;
                        let section = pending.settings_section;
                        cx.defer(move |cx| {
                            let _ = cx.update_window(window, |_, window, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    if this.product.is_none()
                                        && this.workspace.read(cx).current_route() == expected
                                    {
                                        this.open_product_with_section(route, section, window, cx);
                                    }
                                });
                            });
                        });
                    }
                    this.start_schedule(cx);
                    this.watch_preferences(cx);
                    this.start_lifecycle(cx);
                    this.watch_updates(cx);
                    this.open_onboarding_if_needed(cx);
                    let vault = vault.clone();
                    cx.spawn(async move |this, cx| {
                        let result = match recovery {
                            Ok(reply) => reply.receive().await,
                            Err(error) => Err(error),
                        };
                        let _ = this.update(cx, |this, cx| match result {
                            Ok(reports) => {
                                for capture in reports {
                                    this.recovered_at_startup(capture, vault.clone(), cx);
                                }
                            }
                            Err(error) => {
                                tracing::error!(%error, "interrupted capture recovery failed on startup");
                                this.status(
                                    &format!("Interrupted recording recovery failed: {error}"),
                                    cx,
                                );
                            }
                        });
                        let _ = this.update(cx, |this, cx| {
                            if let (Some(services), Some(native)) =
                                (this.services.clone(), this.native.as_ref())
                            {
                                retry::start(
                                    this.runtime.clone(),
                                    services,
                                    native.providers.clone(),
                                    cx,
                                );
                            }
                        });
                    })
                    .detach();
                    lock::resume_deferred_recoveries(cx);
                }
                Err(error) => {
                    this.pending_product = None;
                    this.startup_error = Some(error.to_string());
                    this.status(&format!("Meeting startup failed: {error}"), cx);
                }
            });
        })
        .detach();
        let trial_dialogs =
            cx.new(|cx| crate::product::trial::TrialDialogs::new(runtime.clone(), cx));
        subscriptions.push(cx.subscribe(
            &trial_dialogs,
            |this, _, event: &crate::product::OpenWorkspaceSection, cx| {
                this.leave_product(Route::settings(event.0), cx)
            },
        ));
        #[cfg(not(target_os = "macos"))]
        cx.set_global(QuitDrainClosing(false));
        let app_weak = cx.weak_entity();
        subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
            let _ = app_weak.update(cx, |this, cx| {
                if !(this.closing || this.writers_paused) {
                    return;
                }
                // Let quit shortcuts pass through to raw `KeyDownEvent` handlers so held
                // auto-repeat events (`event.is_held`) cannot trigger force-quit. Once the drain
                // deadline has passed, bypass keybindings (which don't carry `is_held`) so raw
                // `KeyDownEvent` handlers enforce the repeat guard before force-quitting.
                if is_quit_shortcut(&event.keystroke) {
                    if this.drain_timed_out && crate::ui::a11y::is_window_input_blocked(window, cx)
                    {
                        cx.stop_propagation();
                    }
                    return;
                }
                if crate::ui::a11y::is_window_input_blocked(window, cx) {
                    cx.stop_propagation();
                }
            });
        }));
        Self {
            window: window.window_handle(),
            focus: cx.focus_handle(),
            restore_focus: None,
            pre_gate_focus: None,
            gate_active: false,
            #[cfg(test)]
            force_window_chrome: false,
            notifications: notifications::Notifications::default(),
            schedule: Default::default(),
            preferences_task: None,
            runtime,
            chrome: chrome::Chrome::default(),
            workspace,
            editor: None,
            meeting: None,
            meeting_host,
            main_window_active: window.is_window_active(),
            plan_on_screen: window
                .is_window_active()
                .then(|| Self::poll_plan_on_screen(cx)),
            floating_pinned_session: None,
            automation,
            dictation,
            _recording_shortcut: recording_shortcut,
            product: None,
            pending_product: None,
            onboarding_checked: false,
            startup_error: None,
            trial_dialogs,
            services: None,
            native: None,
            editor_vault,
            writers_paused: false,
            #[cfg(test)]
            host_effects,
            background_cancel: desktop_runtime::CancellationToken::new(),
            lifecycle: lifecycle::Lifecycle::new(tray_settings),
            toasts,
            capture_session: None,
            meeting_open: false,
            closing: false,
            quit_confirming: false,
            drain_timed_out: false,
            drained: false,
            subscriptions,
            editor_subscriptions: Vec::new(),
            meeting_subscription: None,
            product_subscriptions: Vec::new(),
            pins_revision: None,
            pins_saving: false,
            pins_pending: None,
            note_windows: Default::default(),
            note_subscriptions: Default::default(),
        }
    }

    pub fn native_event(
        &mut self,
        event: crate::native_events::NativeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::native_events::NativeEvent;
        match event {
            NativeEvent::NewNote => {
                self.show_main(window, cx);
                self.new_note(cx);
            }
            NativeEvent::About => self.show_about(cx),
            NativeEvent::ReportProblem => {
                self.show_main(window, cx);
                self.leave_product(Route::settings("privacy"), cx);
            }
            NativeEvent::WhatsNew => {
                self.show_main(window, cx);
                release_notes::open_changelog_route(self, cx);
            }
            NativeEvent::Quit => self.quit_now(window, cx),
            NativeEvent::Action(action) => self.lifecycle_action(action, window, cx),
            NativeEvent::DeepLink { raw, .. } => {
                match desktop_runtime::deeplink::DeepLink::parse(&raw) {
                    Ok(desktop_runtime::deeplink::DeepLink::OnboardingComplete) => {
                        let Some(services) = self.services.clone() else {
                            return;
                        };
                        let Some(session) = services.capture.take_update().session else {
                            return;
                        };
                        let active = session.clone();
                        let reply = self.runtime.read(desktop_runtime::CancellationToken::new(), move |services| async move {
                        let rows = services.executor.execute("SELECT id FROM sessions WHERE id=? AND deleted_at IS NULL AND CASE WHEN json_valid(event_json) THEN json_extract(event_json,'$.tracking_id') END='takeaway-onboarding-demo-v1'".into(), vec![serde_json::json!(session.0)]).await.map_err(|error| ServiceError::Failed(error.to_string().into()))?;
                        Ok(!rows.is_empty())
                    });
                        cx.spawn(async move |this, cx| {
                            let result: desktop_runtime::Result<()> = async {
                                if reply?.receive().await? && services.capture.is_active(&active) {
                                    services
                                        .capture
                                        .stop()?
                                        .await
                                        .map_err(|_| ServiceError::Closed)??;
                                }
                                Ok(())
                            }
                            .await;
                            if let Err(error) = result {
                                let _ =
                                    this.update(cx, |this, cx| this.status(&error.to_string(), cx));
                            }
                        })
                        .detach();
                    }
                    Err(error) => self.status(&error.to_string(), cx),
                }
            }
        }
    }

    /// Call whenever the main window hides, so global shortcuts are never left paused in a
    /// hidden shortcut recorder.
    pub fn main_window_hidden(&mut self, cx: &mut Context<Self>) {
        if let Some(product) = &self.product {
            product.update(cx, |product, cx| product.cancel_shortcut_capture(cx));
        }
    }

    fn summary_completed(&mut self, session: SessionId, title: &str, cx: &mut Context<Self>) {
        crate::meeting::automation::summary_ready(&session, title, cx);
        crate::product::local::webhooks::dispatch(
            &self.runtime,
            crate::product::local::webhooks::Trigger::NoteEnhanced,
            session,
        );
    }

    pub fn native_tick(&mut self, cx: &mut Context<Self>) {
        self.sync_recording_title(cx);
        self.poll_downloads(cx);
        let Some(services) = &self.services else {
            return;
        };
        self.meeting_host.tick(services, cx);
        let update = services.capture.take_update();
        match update.phase {
            Phase::Loading | Phase::Listening | Phase::Finalizing => {
                if self.capture_session.is_none() && update.session.is_some() {
                    crate::telemetry::track(
                        "recording_started",
                        &[("provider", serde_json::json!(update.provider.as_ref()))],
                    );
                }
                retry::kick_if_replaced(&self.capture_session, &update.session, cx);
                self.capture_session = update.session
            }
            Phase::Idle => {
                if let Some(session) = self.capture_session.take() {
                    retry::kick("recording_ended", cx);
                    crate::telemetry::track("recording_completed", &[]);
                    lock::capture_ended(&session, cx);
                    crate::meeting::automation::capture_completed(cx);
                    if !self.closing && !self.shutdown_begun() {
                        let runtime = self.runtime.clone();
                        crate::workspace::SummaryJobs::global(cx).update(cx, |jobs, cx| {
                            jobs.recording_stopped(runtime, session.clone(), cx)
                        });
                    }
                    crate::product::local::webhooks::dispatch(
                        &self.runtime,
                        crate::product::local::webhooks::Trigger::MeetingCompleted,
                        session,
                    );
                    self.follow_account_gate(cx);
                }
            }
            Phase::Failed => {
                if let Some(session) = self.capture_session.take() {
                    retry::kick("recording_failed", cx);
                    crate::telemetry::track("recording_failed", &[]);
                    lock::capture_ended(&session, cx);
                    self.follow_account_gate(cx);
                }
            }
        }
        self.schedule_capture_phase(cx);
    }

    pub(super) fn has_window_chrome(&self) -> bool {
        #[cfg(test)]
        if self.force_window_chrome {
            return true;
        }
        !cfg!(target_os = "macos")
    }

    fn sync_input_blocked(&self, cx: &mut gpui::App) {
        #[cfg(not(target_os = "macos"))]
        cx.set_global(QuitDrainClosing(self.closing));
        crate::ui::a11y::set_window_input_blocked(
            self.window,
            self.closing || self.writers_paused,
            cx,
        );
    }

    pub(super) fn resume_writers(&mut self, cx: &mut Context<Self>) {
        self.writers_paused = false;
        self.sync_input_blocked(cx);
        if self.closing || self.drained || self.shutdown_begun() {
            cx.notify();
            return;
        }
        self.background_cancel = desktop_runtime::CancellationToken::new();
        crate::editor::AttachmentService::resume_imports(&self.editor_vault);
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.set_read_only(false, cx));
        }
        let note = self.workspace.read(cx).note().clone();
        note.update(cx, |note, cx| note.resume_summaries(cx));
        for window in self.note_windows.values() {
            let _ = window.update(cx, |view, _, cx| view.resume(cx));
        }
        cx.notify();
    }

    fn can_flush_drafts(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pins_saving
            || self.pins_pending.is_some()
            || self.note_windows.values().any(|window| {
                window
                    .read(cx)
                    .is_ok_and(|view| view.note().read(cx).has_unsaved_title(cx))
            })
        {
            return false;
        }
        let mounted_editor = self
            .editor
            .as_ref()
            .map(|editor| editor.read(cx).init.session_id.clone());
        self.workspace.update(cx, |view, cx| {
            view.can_flush_to_close(mounted_editor.as_ref(), cx)
        })
    }

    fn start_draft_flushes(
        &mut self,
        pause: bool,
        cx: &mut Context<Self>,
    ) -> BoxFuture<'static, desktop_runtime::Result<()>> {
        let dirty_editor = pause
            .then(|| {
                self.editor
                    .as_ref()
                    .filter(|editor| editor.read(cx).is_dirty())
                    .cloned()
            })
            .flatten();
        let editor_flush = self.editor.as_ref().map(|editor| {
            editor.update(cx, |editor, cx| {
                if pause {
                    editor.set_read_only(true, cx);
                }
                editor.flush()
            })
        });
        let main_note = self.workspace.read(cx).note().clone();
        let summaries = main_note.update(cx, |note, cx| note.flush_summaries(pause, cx));
        let transcript = main_note.update(cx, |note, cx| note.flush_transcript(pause, cx));
        let mut dirty_notes = Vec::new();
        if pause {
            if !summaries.is_empty() {
                dirty_notes.push(main_note);
            }
            for window in self.note_windows.values() {
                if let Ok(note) = window.read(cx).map(|view| view.note())
                    && note.read(cx).has_unsaved_summary(cx)
                {
                    dirty_notes.push(note);
                }
            }
        }
        let notes = self
            .note_windows
            .values()
            .filter_map(|window| {
                window
                    .update(cx, |view, _, cx| {
                        if pause {
                            view.pause(cx)
                        } else {
                            view.flush(false, cx)
                        }
                    })
                    .ok()
            })
            .collect::<Vec<_>>();
        let (wake_tx, mut wake_rx) = futures::channel::mpsc::unbounded::<()>();
        let rename_failed = Arc::new(AtomicBool::new(false));
        let mut subscriptions = Vec::new();
        if let Some(editor) = &dirty_editor {
            let tx = wake_tx.clone();
            subscriptions.push(cx.observe(editor, move |_, _, _| {
                let _ = tx.unbounded_send(());
            }));
        }
        for note in &dirty_notes {
            let tx = wake_tx.clone();
            subscriptions.push(cx.observe(note, move |_, _, _| {
                let _ = tx.unbounded_send(());
            }));
            let tx = wake_tx.clone();
            let failed = rename_failed.clone();
            subscriptions.push(cx.subscribe(note, move |_, _, event: &NoteEvent, _| {
                if matches!(event, NoteEvent::RenameFailed) {
                    failed.store(true, Ordering::SeqCst);
                    let _ = tx.unbounded_send(());
                }
            }));
        }
        drop(wake_tx);
        let runtime = self.runtime.clone();
        Box::pin(cx.spawn(async move |_, cx| -> desktop_runtime::Result<()> {
            let _subscriptions = subscriptions;
            let mut first_error = None;
            if let Some(flush) = editor_flush
                && let Err(error) = flush
                    .await
                    .map_err(|_| ServiceError::Closed)
                    .and_then(|result| result)
            {
                first_error.get_or_insert(error);
            }
            for summary in summaries.into_iter().chain(transcript) {
                if let Err(error) = summary
                    .await
                    .map_err(|_| ServiceError::Closed)
                    .and_then(|result| result)
                {
                    first_error.get_or_insert(error);
                }
            }
            for note in notes {
                if let Err(error) = note.await {
                    first_error.get_or_insert(error);
                }
            }
            if let Some(error) = first_error {
                return Err(error);
            }
            if let Some(editor) = dirty_editor {
                let editor = editor.downgrade();
                while editor
                    .read_with(cx, |editor, _| editor.is_dirty())
                    .map_err(|_| ServiceError::Closed)?
                {
                    if wake_rx.next().await.is_none() {
                        return Err(ServiceError::Closed);
                    }
                }
            }
            for note in dirty_notes {
                let note = note.downgrade();
                loop {
                    if rename_failed.load(Ordering::SeqCst) {
                        return Err(ServiceError::Failed("Title save failed.".into()));
                    }
                    let (unsaved_summary, renaming, unsaved_title) = note
                        .read_with(cx, |note, cx| {
                            (
                                note.has_unsaved_summary(cx),
                                note.is_renaming(),
                                note.has_unsaved_title(cx),
                            )
                        })
                        .map_err(|_| ServiceError::Closed)?;
                    match (unsaved_summary, renaming, unsaved_title) {
                        (false, false, false) => break,
                        (false, false, true) => return Err(ServiceError::Busy),
                        _ => {
                            if wake_rx.next().await.is_none() {
                                return Err(ServiceError::Closed);
                            }
                        }
                    }
                }
            }
            runtime.flush()?.receive().await
        }))
    }

    fn flush_drafts(
        &mut self,
        cx: &mut Context<Self>,
    ) -> BoxFuture<'static, desktop_runtime::Result<()>> {
        if !self.can_flush_drafts(cx) {
            return Box::pin(async { Err(ServiceError::Busy) });
        }
        self.start_draft_flushes(false, cx)
    }

    fn open_note_window(&mut self, id: Option<SessionId>, cx: &mut Context<Self>) {
        self.note_windows
            .retain(|_, window| window.read(cx).is_ok());
        self.note_subscriptions
            .retain(|id, _| self.note_windows.contains_key(id));
        if let Some(id) = &id
            && let Some(window) = self.note_windows.get(id)
        {
            let _ = window.update(cx, |_, window, _| window.activate_window());
            return;
        }
        if crate::product::account::gated(cx) && !self.meeting_live() {
            return;
        }
        if self.note_windows.len() >= 16 || self.writers_paused || self.closing {
            self.status(
                "Close a note window or finish pending work before opening another.",
                cx,
            );
            return;
        }
        let request = match id {
            Some(id) => self
                .runtime
                .open_session(id, desktop_runtime::CancellationToken::new()),
            None => self.runtime.create_note("".into()),
        };
        cx.spawn(async move |this, cx| {
            let result = match request {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                let result = result.and_then(|note| {
                    let id = note.summary.id.clone();
                    if this.closing || this.writers_paused || this.note_windows.len() >= 16 {
                        return Err(ServiceError::Busy);
                    }
                    if crate::product::account::gated(cx) && !this.meeting_live() {
                        return Ok(());
                    }
                    if let Some(window) = this.note_windows.get(&id) {
                        let _ = window.update(cx, |_, window, _| window.activate_window());
                        return Ok(());
                    }
                    let options = crate::platform::windows::WindowIdentity::Note(id.clone())
                        .options(None, cx)?;
                    let runtime = this.runtime.clone();
                    let vault = this.editor_vault.clone();
                    let workspace = this.workspace.downgrade();
                    let app = cx.weak_entity();
                    let window = cx
                        .open_window(options, move |window, cx| {
                            cx.new(|cx| {
                                let mut view = crate::note_window::NoteWindow::new(
                                    runtime, note, vault, workspace, window, cx,
                                );
                                view.set_app(app);
                                view
                            })
                        })
                        .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
                    let view = window
                        .update(cx, |_, _, cx| cx.entity())
                        .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
                    let subscriptions = this.note_window_subscriptions(&view, cx);
                    this.note_subscriptions.insert(id.clone(), subscriptions);
                    this.note_windows.insert(id, window);
                    Ok(())
                });
                if let Err(error) = result {
                    this.status(&error.to_string(), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn pause_writers(
        &mut self,
        cx: &mut Context<Self>,
    ) -> BoxFuture<'static, desktop_runtime::Result<()>> {
        if self.closing
            || self.drained
            || self.shutdown_begun()
            || self.services.as_ref().is_some_and(|s| {
                matches!(
                    s.capture.take_update().phase,
                    Phase::Loading | Phase::Listening | Phase::Finalizing
                )
            })
            || !self.can_flush_drafts(cx)
        {
            return Box::pin(async { Err(ServiceError::Busy) });
        }
        self.writers_paused = true;
        self.sync_input_blocked(cx);
        self.background_cancel.cancel();
        cx.notify();
        let drain_imports = crate::editor::AttachmentService::pause_imports(&self.editor_vault);
        let import_drain_timeout = cx.background_executor().timer(Duration::from_secs(10));
        let flush = self.start_draft_flushes(true, cx);
        let runtime = self.runtime.clone();
        Box::pin(async move {
            let drained = {
                let drain = std::pin::pin!(drain_imports);
                let timeout = std::pin::pin!(import_drain_timeout);
                matches!(
                    futures::future::select(drain, timeout).await,
                    futures::future::Either::Left(_)
                )
            };
            if !drained {
                return Err(ServiceError::Failed(
                    "Attachment import did not finish in time; try again once the transfer completes."
                        .into(),
                ));
            }
            flush.await?;
            runtime
                .submit(|services| async move {
                    services
                        .executor
                        .execute("PRAGMA wal_checkpoint(TRUNCATE)".into(), vec![])
                        .await
                        .map_err(|e| ServiceError::Failed(e.to_string().into()))?;
                    Ok(())
                })?
                .receive()
                .await
        })
    }

    /// Keeps the app-wide account in step with the platform sign-in, and loads a saved one.
    fn watch_platform(
        &mut self,
        account: crate::application_services::PlatformAccount,
        cx: &mut Context<Self>,
    ) {
        cx.set_global(account.clone());
        if crate::product::account::official(crate::platform::package::channel()) {
            cx.set_global(crate::product::account::Required);
        }
        // Before the onboarding check reads it, so a kept sign-in never sees the sign-in step.
        crate::product::account::set(account.platform.account(), cx);
        let mut accounts = account.platform.accounts();
        cx.spawn(async move |this, cx| {
            let load = account.refresh();
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = load.await {
                        tracing::warn!(%error, "could not load the signed-in account");
                    }
                })
                .detach();
            let mut kicked_for = None;
            loop {
                let current = accounts.borrow_and_update().clone();
                if this
                    .update(cx, |this, cx| {
                        let viewer = current.user.as_ref().map(|user| user.id.clone());
                        // Signed in or the plan changed: audio waiting may go through now.
                        if retry::standing_changed(&mut kicked_for, &current) {
                            retry::kick("account_changed", cx);
                        }
                        crate::product::account::set(current, cx);
                        // Signing out, or in as someone else, takes the connected links.
                        crate::product::local::connections::refresh(cx);
                        this.workspace
                            .update(cx, |view, cx| view.set_viewer(viewer, cx));
                        cx.notify();
                    })
                    .is_err()
                    || accounts.changed().await.is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn save_pins(&mut self, routes: Arc<[Route]>, cx: &mut Context<Self>) {
        if self.pins_saving {
            self.pins_pending = Some(routes);
            return;
        }
        let Some(base) = self.pins_revision.clone() else {
            return;
        };
        let reply = match pins::save(&self.runtime, base, routes.clone()) {
            Ok(reply) => reply,
            Err(error) => {
                self.pins_pending = Some(routes);
                self.status(&format!("Pins not saved: {error}"), cx);
                return;
            }
        };
        self.pins_saving = true;
        cx.spawn(async move |this, cx| {
            let result = reply.receive().await;
            let _ = this.update(cx, |this, cx| {
                this.pins_saving = false;
                match result {
                    Ok(revision) => {
                        this.pins_revision = Some(revision);
                        if let Some(routes) = this.pins_pending.take() {
                            this.save_pins(routes, cx);
                        }
                    }
                    Err(error) => {
                        this.pins_pending.get_or_insert(routes);
                        this.status(
                            &format!("Pins not saved; in-memory tabs retained: {error}"),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Once after startup recovery, then every minute.
    fn start_retention(
        &self,
        vault: PathBuf,
        activities: retention::Activities,
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let paused = this
                    .update(cx, |this, _| this.writers_paused || this.closing)
                    .unwrap_or(true);
                if !paused {
                    let (work, vault, activities) =
                        (runtime.clone(), vault.clone(), activities.clone());
                    let reply = runtime.service(move |services| async move {
                        let shutdown = services.shutdown_requested.clone();
                        tokio::select! {
                            biased;
                            _ = shutdown.cancelled() => Err(ServiceError::Cancelled),
                            result = retention::sweep(&work, vault, activities) => result,
                        }
                    });
                    match async { reply?.receive().await }.await {
                        Err(ServiceError::Closed | ServiceError::Cancelled) => break,
                        Err(error) => tracing::warn!(%error, "audio retention sweep failed"),
                        Ok(()) => {}
                    }
                }
                cx.background_executor().timer(retention::SWEEP_EVERY).await;
                if this.update(cx, |_, _| ()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// An interrupted recording that recovery couldn't finish blocks new recordings in its note
    /// until a later launch recovers it or the user discards it here.
    fn offer_discard(
        &self,
        capture: recovery::InterruptedCapture,
        vault: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let activities = self
            .services
            .as_ref()
            .map(|services| services.capture.activities.clone())
            .unwrap_or_default();
        offer_discard(self.runtime.clone(), vault, activities, capture, cx);
    }

    /// App errors appear as error toasts.
    pub fn status(&mut self, message: &str, cx: &mut Context<Self>) {
        let mut toast = toasts::Toast::error(message.to_owned()).id(message.to_owned());
        if message == crate::product::account::PLAN_LIMIT {
            toast = toast
                .localized_action(crate::i18n::t_resolved("Choose a plan", cx), |_, cx| {
                    crate::product::account::open_checkout(cx)
                });
        } else if message == crate::product::account::TRIAL_PAUSED {
            let app = cx.weak_entity();
            toast = toast.localized_action(
                crate::i18n::t_resolved("Use on-device", cx),
                move |_, cx| {
                    let _ = app.update(cx, |this, cx| {
                        this.leave_product(Route::settings("transcription"), cx)
                    });
                },
            );
        }
        toasts::show(toast, cx);
    }

    fn workspace_event(
        &mut self,
        event: &WorkspaceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WorkspaceEvent::AttachFile(id) => {
                if let Some(editor) = &self.editor
                    && &editor.read(cx).init.session_id == id
                {
                    editor.update(cx, |editor, cx| editor.choose_attachment(cx));
                }
            }
            WorkspaceEvent::SessionsDeleted(ids) => {
                if self
                    .editor
                    .as_ref()
                    .is_some_and(|editor| ids.contains(&editor.read(cx).init.session_id))
                {
                    self.editor_subscriptions.clear();
                    self.editor = None;
                }
                self.close_note_windows(ids, cx);
                cx.notify();
            }
            WorkspaceEvent::OpenEditor {
                session_id,
                document,
            } => self.open_editor(session_id.clone(), document.clone(), window, cx),
            WorkspaceEvent::Meeting(intent) => self.open_meeting(intent.clone(), window, cx),
            WorkspaceEvent::Product(route) => self.open_product(route.clone(), window, cx),
        }
    }

    fn open_editor(
        &mut self,
        session_id: SessionId,
        document: DocumentSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = &self.editor
            && editor.read(cx).init.session_id == session_id
        {
            self.workspace.update(cx, |workspace, cx| {
                workspace.set_editor_content(&session_id, editor.clone().into(), cx)
            });
            return;
        }
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).is_dirty())
        {
            self.status(
                "Unsaved editor retained. Save before opening another note.",
                cx,
            );
            return;
        }
        self.pending_product = None;
        let return_focus = self.workspace.read(cx).focus_handle(cx);
        let editor = cx.new(|cx| {
            let mut editor = EditorPane::new(
                LaneContext {
                    runtime: self.runtime.clone(),
                },
                EditorInit {
                    session_id: session_id.clone(),
                    document,
                    return_focus,
                },
                window,
                cx,
            );
            editor.configure_attachments(self.editor_vault.clone(), cx);
            let records = cx.new(|cx| {
                crate::workspace::MeetingRecords::new(
                    self.runtime.clone(),
                    crate::editor::AttachmentService::new(
                        self.runtime.clone(),
                        self.editor_vault.clone(),
                    ),
                    session_id.clone(),
                    cx,
                )
            });
            editor.set_footer(Some(records.into()), cx);
            editor
        });
        self.editor_subscriptions = vec![
            cx.subscribe(&editor, |this, editor, event, cx| match event {
                EditorEvent::Dirty { session_id, dirty } => {
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_session_dirty(session_id.clone(), *dirty, cx)
                    })
                }
                EditorEvent::Saved(snapshot) => {
                    let dirty = editor.read(cx).is_dirty();
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_session_dirty(snapshot.session_id.clone(), dirty, cx)
                    });
                }
                EditorEvent::SaveFailed { session_id, .. } => {
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_session_dirty(session_id.clone(), true, cx)
                    });
                }
                EditorEvent::OpenLink(url) => {
                    if url.starts_with("https://")
                        || url.starts_with("http://")
                        || url.starts_with("mailto:")
                    {
                        cx.open_url(url);
                    } else {
                        this.status("This kind of link is not supported.", cx);
                    }
                }
                EditorEvent::OpenAttachment(id) => {
                    let attachments = crate::editor::AttachmentService::new(
                        this.runtime.clone(),
                        this.editor_vault.clone(),
                    );
                    let session = editor.read(cx).init.session_id.clone();
                    let id = id.0.to_string();
                    let runtime = this.runtime.clone();
                    cx.spawn(async move |this, cx| {
                        let result = async {
                            let attachment = attachments
                                .resolve(session, id, desktop_runtime::CancellationToken::new())
                                .await
                                .map_err(|error| ServiceError::Failed(error.into()))?;
                            runtime
                                .service(move |_| async move {
                                    tokio::task::spawn_blocking(move || {
                                        crate::platform::os::open(attachment.path.as_ref())
                                    })
                                    .await
                                    .map_err(|error| {
                                        ServiceError::Failed(error.to_string().into())
                                    })?
                                    .map_err(|error| ServiceError::Failed(error.to_string().into()))
                                })?
                                .receive()
                                .await
                        }
                        .await;
                        if let Err(error) = result {
                            let _ = this.update(cx, |this, cx| this.status(&error.to_string(), cx));
                        }
                    })
                    .detach();
                }
            }),
            cx.subscribe(&editor, |this, _, event, cx| match event {
                EditorRequest::OpenSession(id) => this.workspace.update(cx, |workspace, cx| {
                    workspace.open_session(SessionId(id.clone().into()), cx)
                }),
                EditorRequest::OpenTask(route) => this.workspace.update(cx, |workspace, cx| {
                    workspace.open_route(route.clone(), true, cx)
                }),
                EditorRequest::MentionSearch { .. } => {}
            }),
        ];
        self.workspace.update(cx, |workspace, cx| {
            workspace.set_editor_content(&session_id, editor.clone().into(), cx)
        });
        self.editor = Some(editor);
        self.meeting_open = false;
        cx.notify();
    }

    /// Live recording markers and the floating bar follow the live meeting.
    fn live_changed(&mut self, cx: &mut Context<Self>) {
        for (session, active) in self.meeting_host.recording_changes(cx) {
            self.workspace.update(cx, |workspace, cx| {
                workspace.set_recording(session, active, cx)
            });
        }
        self.sync_floating_bar(cx);
    }

    fn open_meeting(&mut self, intent: MeetingIntent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(intent, MeetingIntent::Start { .. })
            && (self.writers_paused || self.closing || self.drained || self.shutdown_begun())
        {
            let error = ServiceError::Failed("Finish pending work before starting capture.".into());
            self.meeting_failed(&intent, &error, cx);
            return;
        }
        if matches!(intent, MeetingIntent::Start { .. }) && crate::product::account::gated(cx) {
            self.meeting_failed(
                &intent,
                &ServiceError::Failed("Sign in to record".into()),
                cx,
            );
            self.follow_account_gate(cx);
            return;
        }
        let Some(services) = self.services.clone() else {
            let error = ServiceError::Failed("Meeting services are still starting or recovery failed. Retry after resolving the startup error.".into());
            self.meeting_failed(&intent, &error, cx);
            return;
        };
        self.pending_product = None;
        // Recording happens inside the note itself; only an explicit open shows the meeting pane.
        let reply = match &intent {
            MeetingIntent::Start { session_id } => Some(host::start(&services, session_id.clone())),
            MeetingIntent::Stop => Some(host::stop(&services)),
            MeetingIntent::Open(_) => None,
        };
        if let Some(reply) = reply {
            let intent = intent.clone();
            cx.spawn(async move |this, cx| {
                if let Err(error) = host::acknowledged(reply).await {
                    let _ = this.update(cx, |this, cx| this.meeting_failed(&intent, &error, cx));
                }
            })
            .detach();
            return;
        }
        let meeting = cx.new(|cx| {
            MeetingPane::new(
                LaneContext {
                    runtime: self.runtime.clone(),
                },
                intent,
                window,
                cx,
            )
        });
        self.meeting_subscription = Some(cx.subscribe(&meeting, |this, _, event, cx| {
            match event {
                MeetingEvent::NoteEnhanced(session) => {
                    this.summary_completed(session.clone(), "", cx);
                }
                MeetingEvent::Recording { session_id, active } => {
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_recording(session_id.clone(), *active, cx)
                    })
                }
                MeetingEvent::OpenSession(id) => this
                    .workspace
                    .update(cx, |workspace, cx| workspace.open_session(id.clone(), cx)),
                MeetingEvent::Failed(error) => {
                    let raw = error.to_string();
                    this.status(
                        &crate::product::account::limit_message(&raw).unwrap_or(raw),
                        cx,
                    );
                }
            }
        }));
        self.meeting = Some(meeting);
        self.meeting_open = true;
        cx.notify();
    }

    /// A start's failure shows in every note showing that note, in whichever window; anything
    /// else, or a note no window shows, is a toast.
    fn meeting_failed(
        &mut self,
        intent: &MeetingIntent,
        error: &ServiceError,
        cx: &mut Context<Self>,
    ) {
        let mut shown = false;
        if let MeetingIntent::Start { session_id } = intent {
            let mut notes = vec![self.workspace.read(cx).note().clone()];
            for window in self.note_windows.values() {
                notes.extend(window.update(cx, |view, _, _| view.note()));
            }
            for note in notes {
                shown |= note.update(cx, |note, cx| note.start_failed(session_id, error, cx));
            }
        }
        if !shown {
            self.status(&error.to_string(), cx);
        }
    }

    fn open_product(&mut self, route: ProductRoute, window: &mut Window, cx: &mut Context<Self>) {
        self.open_product_with_section(route, None, window, cx);
    }

    fn open_product_with_section(
        &mut self,
        route: ProductRoute,
        section: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(native) = &self.native else {
            if let Some(error) = &self.startup_error {
                self.status(&format!("Native services failed to start: {error}"), cx);
            } else {
                let workspace_route = self.workspace.read(cx).current_route();
                let settings_section = section.or_else(|| match (&route, &workspace_route) {
                    (ProductRoute::Settings, Route::Settings(section)) => Some(section.to_string()),
                    _ => None,
                });
                self.pending_product = Some(PendingProduct {
                    route,
                    workspace_route,
                    settings_section,
                });
            }
            return;
        };
        self.pending_product = None;
        let local = native.local.clone();
        let scope = native
            .account
            .as_ref()
            .map(|account| account.scope())
            .unwrap_or_default();
        // While an official build has no sign-in, onboarding or the sign-in step is all that
        // opens.
        let gated = crate::product::account::gated(cx) && !self.meeting_live();
        let current = self.product_route(cx);
        let route = match route {
            ProductRoute::Onboarding => route,
            ProductRoute::SignIn if gated && !matches!(current, Some(ProductRoute::SignIn)) => {
                route
            }
            ProductRoute::SignIn => return,
            _ if !gated => route,
            _ if matches!(
                current,
                Some(ProductRoute::Onboarding | ProductRoute::SignIn)
            ) =>
            {
                return;
            }
            _ => ProductRoute::SignIn,
        };
        // The sign-in step covers the workspace without closing it, so unsaved edits wait under it.
        let sign_in = matches!(route, ProductRoute::SignIn);
        if self
            .product
            .as_ref()
            .is_some_and(|product| !product.update(cx, |product, cx| product.can_close(cx)))
        {
            return;
        }
        if !sign_in
            && self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.read(cx).is_dirty())
        {
            self.status("Save the note before opening this service.", cx);
            return;
        }
        if !sign_in
            && !self
                .workspace
                .update(cx, |workspace, cx| workspace.can_close(cx))
        {
            return;
        }
        let general_settings = matches!(route, ProductRoute::Settings);
        let settings_section = section.or_else(|| match self.workspace.read(cx).current_route() {
            Route::Settings(section) => Some(section.to_string()),
            _ => None,
        });
        let product = cx.new(|cx| {
            ProductPane::with_services(
                LaneContext {
                    runtime: self.runtime.clone(),
                },
                route,
                local,
                scope,
                window,
                cx,
            )
        });
        if general_settings && let Some(section) = settings_section {
            product.update(cx, |product, cx| product.navigate_section(&section, cx));
        }
        self.product_subscriptions = vec![
            cx.observe(&product, |_, _, cx| cx.notify()),
            cx.subscribe(&product, |this, _, event, cx| match event {
                ProductEvent::NavigateWorkspace => this.leave_product(Route::Empty, cx),
                ProductEvent::OpenSession(id) => this.leave_product(Route::Session(id.clone()), cx),
                ProductEvent::Failed(error) => this.status(&error.to_string(), cx),
            }),
            cx.subscribe(&product, |this, _, event: &OpenWorkspaceSection, cx| {
                let route = match event.0 {
                    "folders" => Route::Folders,
                    "action-items" | "todo" => Route::ActionItems,
                    "templates" => Route::Templates,
                    "calendar" => Route::Calendar,
                    // Release notes open in a new tab beside Settings.
                    "changelog" => return this.leave_product_to(Route::Changelog, true, cx),
                    _ => Route::settings(event.0),
                };
                this.leave_product(route, cx);
            }),
        ];
        self.product = Some(product);
        cx.notify();
    }

    /// Route guard: a profile that has not finished onboarding opens it.
    fn open_onboarding_if_needed(&mut self, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let key = crate::product::onboarding::NEEDED_KEY.into();
            let stored = crate::product::local::data::setting_value(&runtime, key).await;
            // An unreadable flag skips onboarding.
            let needed =
                stored.is_ok_and(|value| crate::product::onboarding::needed(value.as_ref()));
            let _ = cx.update_window(window, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.onboarding_checked = true;
                    if needed {
                        this.open_product(ProductRoute::Onboarding, window, cx)
                    } else {
                        this.follow_account_gate(cx)
                    }
                })
            });
        })
        .detach();
    }

    /// Re-reads the plan every 30 s while it's on screen; dropped when the window loses focus.
    fn poll_plan_on_screen(cx: &mut Context<Self>) -> gpui::Task<()> {
        let view = cx.entity().downgrade();
        crate::product::account::poll_plan_while_shown(
            cx,
            move |cx| {
                view.upgrade()
                    .is_some_and(|view| view.read(cx).plan_shown(cx))
            },
            |cx| reread_plan(std::time::Duration::from_secs(25), cx),
        )
    }

    /// Billing or the sidebar's plan card is on screen in the focused main window.
    pub(super) fn plan_shown(&self, cx: &App) -> bool {
        self.main_window_active
            && (self
                .product
                .as_ref()
                .is_some_and(|product| product.read(cx).shows_billing())
                || crate::workspace::upgrade_card_shown(cx))
    }

    fn product_route(&self, cx: &App) -> Option<ProductRoute> {
        self.product
            .as_ref()
            .map(|product| product.read(cx).route.clone())
    }

    /// Official builds keep the sign-in step in front while no sign-in is kept, so signing out
    /// or a refused sign-in lands there and signing in returns to the app as it was. A
    /// recording finishes first, and onboarding has its own account step.
    fn follow_account_gate(&mut self, cx: &mut Context<Self>) {
        let gated = crate::product::account::gated(cx);
        match self.product_route(cx) {
            Some(ProductRoute::SignIn) if !gated => {
                self.close_product(cx);
            }
            Some(ProductRoute::Onboarding | ProductRoute::SignIn) => {}
            _ if gated && self.onboarding_checked && !self.meeting_live() => self.open_sign_in(cx),
            _ => {}
        }
    }

    /// Note windows close with the sign-in step, saving first; one that can't save stays open.
    fn open_sign_in(&mut self, cx: &mut Context<Self>) {
        for window in self.note_windows.values() {
            let _ = window.update(cx, |view, window, cx| view.close(window, cx));
        }
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(window, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.open_product(ProductRoute::SignIn, window, cx)
                })
            });
        })
        .detach();
    }

    /// A new note in the main window, leaving any product page so it is seen.
    fn new_note(&mut self, cx: &mut Context<Self>) {
        if self.product.is_some() {
            self.leave_product(Route::Empty, cx);
        }
        if self.product.is_none() {
            self.workspace.update(cx, |view, cx| view.create(false, cx));
        }
    }

    fn leave_product(&mut self, route: Route, cx: &mut Context<Self>) {
        self.leave_product_to(route, false, cx)
    }

    fn leave_product_to(&mut self, route: Route, new_slot: bool, cx: &mut Context<Self>) {
        if self.close_product(cx) {
            self.workspace.update(cx, |workspace, cx| {
                workspace.open_route(route, new_slot, cx)
            });
        }
    }

    /// Closes the product pane over the workspace; `false` when it stays. While an official
    /// build has no sign-in, closing it shows the sign-in step instead.
    fn close_product(&mut self, cx: &mut Context<Self>) -> bool {
        if crate::product::account::gated(cx) && !self.meeting_live() {
            if !matches!(self.product_route(cx), Some(ProductRoute::SignIn)) {
                self.open_sign_in(cx);
            }
            return false;
        }
        if self
            .product
            .as_ref()
            .is_some_and(|product| !product.update(cx, |product, cx| product.can_close(cx)))
        {
            return false;
        }
        self.pending_product = None;
        if self
            .product
            .as_ref()
            .is_some_and(|product| matches!(product.read(cx).route, ProductRoute::Onboarding))
        {
            self.trial_dialogs
                .update(cx, |dialogs, cx| dialogs.skip_started(cx));
        }
        self.product = None;
        self.product_subscriptions.clear();
        let view = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = view.update(cx, |this, cx| {
                if this.product.is_none() {
                    let focus = this.workspace.read(cx).focus_handle(cx);
                    let _ = this
                        .window
                        .update(cx, |_, window, cx| focus.focus(window, cx));
                }
            });
        });
        cx.notify();
        true
    }

    pub fn request_quit(&mut self, cx: &mut Context<Self>) {
        self.request_quit_inner(false, cx);
    }

    pub(super) fn request_quit_after_update(&mut self, cx: &mut Context<Self>) {
        self.request_quit_inner(true, cx);
    }

    /// A quit macOS asked for runs the same drain. One held back by edits that can't close yet
    /// is cancelled so the window says why, and one stuck past the limit goes through anyway.
    fn quit_for_system(&mut self, cx: &mut Context<Self>) {
        self.request_quit(cx);
        if !self.closing && !self.drained {
            crate::platform::terminate::reply(false);
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(QUIT_STUCK_AFTER).await;
            // A recording still finalizing is not stuck: cutting it off would leave it to
            // recovery. The stuck toast's "Quit anyway" stays offered meanwhile.
            while this
                .update(cx, |this, _| this.live_phase().0 == Phase::Finalizing)
                .unwrap_or(false)
            {
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
            if crate::platform::terminate::pending() {
                let _ = this.update(cx, |this, cx| this.force_quit_after_drain(cx));
            }
        })
        .detach();
    }

    fn request_quit_inner(&mut self, release_writer_pause_on_abort: bool, cx: &mut Context<Self>) {
        if self.closing {
            if self.drain_timed_out {
                self.force_quit_after_drain(cx);
            }
            return;
        }
        // A runtime that closed (or never started) has nothing left to drain.
        if self.drained
            || matches!(
                *self.runtime.state().borrow(),
                desktop_runtime::RuntimeState::Closed(_)
            )
        {
            crate::telemetry::track("app_exit_requested", &[]);
            quit_drained(cx);
            return;
        }
        if self.pins_saving || self.pins_pending.is_some() {
            if release_writer_pause_on_abort && self.writers_paused {
                self.resume_writers(cx);
            }
            if !self.pins_saving
                && let Some(routes) = self.pins_pending.take()
            {
                self.save_pins(routes, cx);
            }
            self.status(
                "Pinned tabs are still saving; retry quit after the save completes.",
                cx,
            );
            return;
        }
        if self
            .product
            .as_ref()
            .is_some_and(|product| !product.update(cx, |product, cx| product.can_close(cx)))
        {
            if release_writer_pause_on_abort && self.writers_paused {
                self.resume_writers(cx);
            }
            self.status("Save or restore product edits before quitting.", cx);
            return;
        }
        let flush = self
            .editor
            .as_ref()
            .filter(|editor| editor.read(cx).is_dirty())
            .map(|editor| editor.update(cx, |editor, _| editor.flush()));
        let note = self.workspace.read(cx).note().clone();
        let mut summaries = note.update(cx, |note, cx| note.flush_summaries(true, cx));
        summaries.extend(note.update(cx, |note, cx| note.flush_transcript(true, cx)));
        let notes = self
            .note_windows
            .values()
            .filter_map(|window| window.update(cx, |view, _, cx| view.pause(cx)).ok())
            .collect::<Vec<_>>();
        let pending = self
            .workspace
            .update(cx, |workspace, cx| workspace.save_pending(cx));
        self.closing = true;
        self.drain_timed_out = false;
        self.sync_input_blocked(cx);
        self.background_cancel.cancel();
        cx.notify();
        crate::telemetry::track("app_exit_requested", &[]);
        // Undo windows end at quit so deleted notes do not keep their folders.
        self.workspace
            .update(cx, |workspace, cx| workspace.confirm_pending_deletions(cx));
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.set_read_only(true, cx));
        }
        toasts::show(
            toasts::Toast::loading("Finishing saves and capture before quitting…").id("quit"),
            cx,
        );
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            let mut drain_cx = cx.clone();
            let drain = async {
                // Every started save finishes before the first error stops the quit: dropping
                // the template save would cancel it, and its failed edits restore only from it.
                let saves = async {
                    let mut saved = Vec::new();
                    for flush in flush.into_iter().chain(summaries) { saved.push(flush.await.map_err(|_| ServiceError::Closed).and_then(|result| result)); }
                    for flush in notes { saved.push(flush.await); }
                    saved.push(pending.await);
                    saved.into_iter().collect::<desktop_runtime::Result<()>>()
                };
                // Alongside the saves, so "Quit anyway" for a stuck save still finds the recording stopped.
                let capture = async {
                    if let Some(services) = services {
                        services.playback.send(playback::Command::Pause)?;
                        stop_capture_for_quit(&services.capture, &drain_cx).await?;
                    }
                    Ok::<(), ServiceError>(())
                };
                let (saved, stopped) = futures::future::join(saves, capture).await;
                saved?;
                stopped?;
                let runtime = this.update(&mut drain_cx, |this, cx| {
                    if !this.workspace.update(cx, |workspace, cx| workspace.can_close(cx)) {
                        return Err(ServiceError::Failed("Save or restore the title and finish pending work before quitting.".into()));
                    }
                    Ok(this.runtime.clone())
                }).map_err(|_| ServiceError::Closed)??;
                let drain = drain_cx.update(|cx| runtime_bridge::drain_before_quit(runtime, cx));
                drain.await
            };
            let stuck = cx.background_executor().timer(QUIT_STUCK_AFTER);
            let result = match futures::future::select(std::pin::pin!(drain), stuck).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(((), drain)) => {
                    // A drain this slow may never end: the next Quit, or "Quit anyway", exits.
                    let _ = this.update(cx, |this, cx| {
                        if this.closing && !this.drain_timed_out {
                            this.drain_timed_out = true;
                            this.show_quit_paused_toast(&ServiceError::Failed("Saves and capture are still finishing.".into()), cx);
                            cx.notify();
                        }
                    });
                    drain.await
                }
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.closing = false;
                    this.drain_timed_out = false;
                    this.drained = true;
                    this.sync_input_blocked(cx);
                    toasts::dismiss("quit", cx);
                    quit_drained(cx);
                }
                Err(error) if this.shutdown_begun() => this.finish_drain(error, cx),
                Err(error) => {
                    this.closing = false;
                    this.drain_timed_out = false;
                    this.sync_input_blocked(cx);
                    // An update-triggered quit owns the pause taken by `install_update`; a storage
                    // move or still-running install keeps its pause until relaunch or abort.
                    if release_writer_pause_on_abort && this.writers_paused {
                        this.resume_writers(cx);
                    } else if !this.writers_paused {
                        this.background_cancel = desktop_runtime::CancellationToken::new();
                        if let Some(editor) = &this.editor { editor.update(cx, |editor, cx| editor.set_read_only(false, cx)); }
                        note.update(cx, |note, cx| note.resume_summaries(cx));
                        for window in this.note_windows.values() { let _ = window.update(cx, |view, _, cx| view.resume(cx)); }
                        cx.notify();
                    } else {
                        cx.notify();
                    }
                    if !this.writers_paused {
                        note.update(cx, |note, cx| {
                            note.reveal_transcript_conflict(cx);
                        });
                        for window in this.note_windows.values() {
                            let _ = window.update(cx, |view, _, cx| {
                                view.reveal_transcript_conflict(cx);
                            });
                        }
                    }
                    crate::platform::terminate::reply(false);
                    // The app is open again, so this one offers no "Quit anyway".
                    toasts::show(toasts::Toast::error("Quit paused").description(error.to_string()).id("quit"), cx);
                }
            });
        }).detach();
    }

    /// The runtime stopped admitting work, so nothing can save again in this process.
    pub(super) fn shutdown_begun(&self) -> bool {
        !matches!(
            *self.runtime.state().borrow(),
            desktop_runtime::RuntimeState::Starting | desktop_runtime::RuntimeState::Ready
        )
    }

    fn show_quit_paused_toast(&self, error: &ServiceError, cx: &mut Context<Self>) {
        let app = cx.entity().downgrade();
        toasts::show(
            toasts::Toast::error("Quit paused")
                .description(error.to_string())
                .id("quit")
                .sticky()
                .action("Quit anyway", move |_, cx| {
                    if app
                        .update(cx, |this, cx| this.force_quit_after_drain(cx))
                        .is_err()
                    {
                        quit_drained(cx);
                    }
                }),
            cx,
        );
    }

    pub(super) fn force_quit_after_drain(&mut self, cx: &mut Context<Self>) {
        self.closing = false;
        self.drain_timed_out = false;
        self.drained = true;
        self.sync_input_blocked(cx);
        toasts::dismiss("quit", cx);
        cx.notify();
        crate::telemetry::track("app_exit_requested", &[]);
        quit_drained(cx);
    }

    /// Handles a raw quit-shortcut `KeyDownEvent` while input is blocked. Returns `true` when
    /// the drain deadline has already passed (force-quitting on a fresh press and swallowing
    /// held repeats so auto-repeat cannot bypass the drain).
    pub(crate) fn handle_quit_shortcut_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.drain_timed_out {
            return false;
        }
        if !event.is_held {
            self.force_quit_after_drain(cx);
        }
        true
    }

    /// Notes stay read-only once the runtime began shutting down. The drain keeps running and
    /// the app quits when it finishes; once the drain deadline is exceeded, "Quit anyway" or a
    /// second explicit quit exits immediately without waiting further.
    fn finish_drain(&mut self, error: ServiceError, cx: &mut Context<Self>) {
        self.drain_timed_out = true;
        cx.notify();
        self.show_quit_paused_toast(&error, cx);
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime.shutdown().await;
            let _ = this.update(cx, |this, cx| {
                if this.drained {
                    return;
                }
                this.closing = false;
                this.drain_timed_out = false;
                this.drained = true;
                this.sync_input_blocked(cx);
                cx.notify();
                match result {
                    Ok(()) => {
                        toasts::dismiss("quit", cx);
                        quit_drained(cx);
                    }
                    Err(error) => {
                        this.show_quit_paused_toast(&error, cx);
                    }
                }
            });
        })
        .detach();
    }
    fn schedule_post_gate_focus_restore(
        &mut self,
        candidate: Option<gpui::FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                let candidate = candidate.filter(|handle| handle != &this.focus);
                if this.closing || this.writers_paused {
                    if this.restore_focus.is_none() {
                        this.restore_focus = candidate;
                    }
                    return;
                }
                if this.gate_active || startup::is_active(cx) || lock::is_gated(cx) {
                    if this.pre_gate_focus.is_none() {
                        this.pre_gate_focus = candidate;
                    }
                    return;
                }
                if window
                    .focused(cx)
                    .is_some_and(|focused| focused.is_rendered(window))
                {
                    return;
                }
                if let Some(previous) = candidate.filter(|handle| handle.is_rendered(window)) {
                    previous.focus(window, cx);
                } else if this.product.is_none() {
                    this.workspace.focus_handle(cx).focus(window, cx);
                }
            });
        });
    }
}

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct QuitDrainClosing(bool);

#[cfg(not(target_os = "macos"))]
impl gpui::Global for QuitDrainClosing {}

#[cfg(not(target_os = "macos"))]
pub(crate) fn is_quit_drain_closing(cx: &gpui::App) -> bool {
    cx.try_global::<QuitDrainClosing>()
        .is_some_and(|closing| closing.0)
}

pub(crate) fn is_quit_shortcut(keystroke: &gpui::Keystroke) -> bool {
    let key = keystroke.key.as_str();
    let modifiers = &keystroke.modifiers;
    if cfg!(target_os = "macos") {
        modifiers.platform && !modifiers.control && !modifiers.alt && key.eq_ignore_ascii_case("q")
    } else {
        (modifiers.alt
            && !modifiers.control
            && !modifiers.platform
            && key.eq_ignore_ascii_case("f4"))
            || (modifiers.control
                && !modifiers.alt
                && !modifiers.platform
                && key.eq_ignore_ascii_case("q"))
    }
}

impl Render for ApplicationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let _ = &self.subscriptions;
        self.sync_notice(window, cx);
        let input_blocked = self.closing || self.writers_paused;
        let onboarding = matches!(
            self.product_route(cx),
            Some(ProductRoute::Onboarding | ProductRoute::SignIn)
        );
        self.sync_input_blocked(cx);
        let startup_active = startup::is_active(cx);
        let lock_gate = (!startup_active).then(|| lock::gate(window, cx)).flatten();
        let gate_active = startup_active || lock_gate.is_some();
        let was_gated = std::mem::replace(&mut self.gate_active, gate_active);
        let gate_entered = !was_gated && gate_active;
        let gate_cleared = was_gated && !gate_active;
        if gate_entered
            && let Some(focused) = window
                .focused(cx)
                .filter(|focused| focused != &self.focus && focused.is_rendered(window))
                .or_else(|| self.restore_focus.clone())
        {
            self.pre_gate_focus = Some(focused);
        }
        let pre_gate = gate_cleared.then(|| self.pre_gate_focus.take()).flatten();
        if input_blocked {
            if self.restore_focus.is_none()
                && let Some(focused) = window.focused(cx)
                && focused != self.focus
                && focused.is_rendered(window)
            {
                self.restore_focus = Some(focused);
            }
            if gate_cleared && self.restore_focus.is_none() {
                self.restore_focus = pre_gate;
            }
            if window
                .focused(cx)
                .is_none_or(|focused| !focused.is_rendered(window))
                || (self.focus.is_rendered(window) && !self.focus.contains_focused(window, cx))
            {
                self.focus.focus(window, cx);
            }
        } else {
            let restore = self.restore_focus.take();
            if self.focus.is_focused(window) {
                if gate_cleared {
                    let candidate = restore.filter(|handle| handle != &self.focus).or(pre_gate);
                    window.blur(cx);
                    self.schedule_post_gate_focus_restore(candidate, window, cx);
                } else if !startup_active
                    && lock_gate.is_none()
                    && !gate_entered
                    && let Some(previous) = restore
                        .as_ref()
                        .filter(|handle| **handle != self.focus && handle.is_rendered(window))
                {
                    previous.focus(window, cx);
                } else if !gate_active && self.product.is_none() {
                    self.workspace.focus_handle(cx).focus(window, cx);
                } else {
                    if gate_active && self.pre_gate_focus.is_none() {
                        self.pre_gate_focus = restore.filter(|handle| handle != &self.focus);
                    }
                    window.blur(cx);
                }
            } else if lock_gate.is_some() {
                if window.focused(cx).is_some() {
                    window.blur(cx);
                }
            } else if gate_cleared {
                self.schedule_post_gate_focus_restore(pre_gate, window, cx);
            }
        }
        let body = if let Some(gate) = startup::gate(window, cx) {
            gate.into_any_element()
        } else if let Some(gate) = lock_gate {
            gate.into_any_element()
        } else {
            div()
                .size_full()
                .relative()
                .flex()
                .flex_col()
                .bg(colors.background)
                .text_color(colors.foreground)
                // The Mac title bar is drawn by the app, so a double-click on the top row asks
                // the system for its title bar action (zoom or minimize, as the person set it).
                .when(cfg!(target_os = "macos"), |view| {
                    view.on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 && event.position.y < gpui::px(38.) {
                            window.titlebar_double_click();
                        }
                    })
                })
                .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    if !(this.closing || this.writers_paused) && this.chrome_key(event, window, cx)
                    {
                        cx.stop_propagation();
                    }
                }))
                .when(self.has_window_chrome(), |view| {
                    view.child(self.title_bar(window, cx))
                })
                .child(
                    div()
                        .id("application-content-scope")
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .when(input_blocked, |view| {
                            view.role(gpui::Role::Group)
                                .a11y_synthetic_children(|builder| {
                                    let node = builder.parent_node();
                                    node.set_hidden();
                                    node.set_disabled();
                                })
                                .capture_any_mouse_down(|_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                })
                                .capture_any_mouse_up(|_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                })
                        })
                        .when_some(self.product.clone(), |view, product| view.child(product))
                        .when(self.product.is_none(), |view| {
                            view.child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.workspace.clone()),
                            )
                            .when_some(
                                self.meeting.clone().filter(|_| self.meeting_open),
                                |view, meeting| {
                                    view.child(
                                        div()
                                            .w(px(420.))
                                            .h_full()
                                            .flex()
                                            .flex_col()
                                            .child({
                                                let hide =
                                                    crate::i18n::t_resolved("Hide transcript", cx);
                                                div()
                                                    .id("hide-meeting")
                                                    .a11y_button(hide.text)
                                                    .a11y_language(hide.locale)
                                                    .px_3()
                                                    .py_2()
                                                    .rounded(crate::ui::theme::radius::CONTROL)
                                                    .cursor_pointer()
                                                    .child(hide.text)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.meeting_open = false;
                                                        cx.notify();
                                                    }))
                                            })
                                            .child(div().flex_1().min_h_0().child(meeting)),
                                    )
                                },
                            )
                        })
                        .when(input_blocked, |view| {
                            view.child(
                                div()
                                    .id("application-input-block")
                                    .absolute()
                                    .inset_0()
                                    .bg(colors.background.opacity(0.35))
                                    .occlude()
                                    .on_any_mouse_down(|_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_scroll(|_, _, cx| {
                                        cx.stop_propagation();
                                    }),
                            )
                        }),
                )
                .child(self.toasts.clone())
                .when_some(
                    self.title_menu(window, cx).filter(|_| !input_blocked),
                    |view, menu| view.child(menu),
                )
                .when(!input_blocked && !onboarding, |view| {
                    view.child(self.trial_dialogs.clone())
                })
                .into_any_element()
        };
        let hook_sheet = crate::meeting::hooks::consent_sheet(window, cx);
        let root = div()
            .size_full()
            .relative()
            .when(input_blocked, |view| view.track_focus(&self.focus))
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if this.closing || this.writers_paused {
                    if is_quit_shortcut(&event.keystroke) {
                        if this.handle_quit_shortcut_key_down(event, cx) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    cx.stop_propagation();
                }
            }))
            .child(body)
            .children(hook_sheet);
        // Untranslated workspace subtrees stay tagged as English; localized views wrap themselves
        // in `LocalizedRoot` / resolved-language scopes.
        crate::i18n::locale_scope("app-locale-root", crate::i18n::SOURCE_LOCALE, root)
    }
}

/// Shows `session` waiting to transcribe while offline. The screenshot harness has no network
/// to lose.
#[doc(hidden)]
pub fn preview_offline(session: SessionId, cx: &mut gpui::App) {
    cx.set_global(retry::Waiting {
        sessions: [session].into(),
        sign_in: false,
        offline: true,
        ..Default::default()
    });
    cx.refresh_windows();
}

/// Reads the plan again unless it was read within `within`.
pub(super) fn reread_plan(within: std::time::Duration, cx: &mut App) {
    if let Some(account) = cx.try_global::<crate::application_services::PlatformAccount>() {
        let recheck = account.recheck(within);
        cx.background_executor()
            .spawn(async move {
                let _ = recheck.await;
            })
            .detach();
    }
}

pub(crate) fn recovery_toast_id(session: &SessionId) -> String {
    format!("capture-recovery-{}", session.0)
}

pub(crate) fn offer_discard(
    runtime: RuntimeHandle,
    vault: PathBuf,
    activities: retention::Activities,
    capture: recovery::InterruptedCapture,
    cx: &mut gpui::App,
) {
    let (session, transcript, retained) = (
        capture.session.clone(),
        capture.transcript.clone(),
        capture.retained,
    );
    toasts::show(
        interrupted_recovery_toast(
            &capture,
            move |window, cx| {
                let work = runtime.clone();
                let activities = activities.clone();
                let (vault, session, transcript) =
                    (vault.clone(), session.clone(), transcript.clone());
                let discard = move |cx: &mut gpui::App| {
                    let reply = work.clone().service(move |_| async move {
                        recovery::discard(&work, &vault, session, transcript, retained, activities)
                            .await
                    });
                    cx.spawn(async move |cx| {
                        if let Err(error) = async { reply?.receive().await }.await {
                            cx.update(|cx| {
                                toasts::error(
                                    format!(
                                        "The interrupted recording could not be discarded: {error}"
                                    ),
                                    cx,
                                )
                            });
                        }
                    })
                    .detach();
                };
                if retained {
                    discard(cx);
                    return;
                }
                // "Don't save" keeps no recording, so discarding loses the only copy of the audio.
                let t = |msgid| crate::i18n::t(msgid, cx);
                let answer = window.prompt(
                    gpui::PromptLevel::Warning,
                    t("Delete this recording for good?"),
                    Some(t("It hasn't been transcribed, and there's no other copy.")),
                    &[
                        gpui::PromptButton::ok(t("Discard")),
                        gpui::PromptButton::cancel(t("Keep")),
                    ],
                    cx,
                );
                cx.spawn(async move |cx| {
                    if answer.await == Ok(0) {
                        cx.update(discard);
                    }
                })
                .detach();
            },
            cx,
        ),
        cx,
    );
}

fn interrupted_recovery_toast(
    capture: &recovery::InterruptedCapture,
    on_discard: impl Fn(&mut Window, &mut gpui::App) + 'static,
    cx: &gpui::App,
) -> toasts::Toast {
    let error = capture
        .result
        .as_ref()
        .err()
        .map(ToString::to_string)
        .unwrap_or_default();
    let error = error.trim();
    let title = if capture.title.is_empty() {
        crate::i18n::t("Untitled", cx)
    } else {
        &capture.title
    };
    let error = crate::product::account::limit_message(error).unwrap_or_else(|| error.to_owned());
    let retry_guidance = "Takeaway keeps trying while it's open, or you can discard the audio.";
    let description = if error.is_empty() {
        retry_guidance.to_owned()
    } else if error.ends_with(['.', '!', '?']) {
        format!("{error} {retry_guidance}")
    } else {
        format!("{error}. {retry_guidance}")
    };
    let discard_label = crate::i18n::t_resolved("Discard", cx);
    toasts::Toast::warning(format!(
        "The interrupted recording in “{title}” could not be recovered"
    ))
    .id(recovery_toast_id(&capture.session))
    .description(description)
    .sticky()
    .localized_action(discard_label, on_discard)
}

/// A quit drain this slow offers "Quit anyway" while it keeps going.
const QUIT_STUCK_AFTER: Duration = Duration::from_secs(15);

/// Stops a real recording before quit and waits for it to finalize. A start that has not
/// claimed the recorder yet has no audio, and a Stop would queue behind it, so quit skips it; a
/// capture that failed keeps its audio for recovery and does not hold quit either.
async fn stop_capture_for_quit(
    capture: &CaptureService,
    cx: &gpui::AsyncApp,
) -> desktop_runtime::Result<()> {
    if !capture.holds_recording() {
        return Ok(());
    }
    let stopped = capture.stop()?.await.unwrap_or(Err(ServiceError::Closed));
    capture_settled(stopped, || capture.take_update().phase, cx).await
}

/// Waits until capture is idle or failed. No deadline: a long recording can finalize for
/// minutes, and failing the quit then reopened the app after the user chose Quit. The drain's
/// stuck toast offers "Quit anyway" meanwhile, and the app quits once finalizing ends.
async fn capture_settled(
    stopped: desktop_runtime::Result<()>,
    phase: impl Fn() -> Phase,
    cx: &gpui::AsyncApp,
) -> desktop_runtime::Result<()> {
    loop {
        match phase() {
            Phase::Idle | Phase::Failed => return Ok(()),
            _ => stopped.clone()?,
        }
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
}

/// Quits after the drain, starting a requested restart first on macOS, where quitting ends
/// the process before `main` regains control.
fn quit_drained(cx: &mut gpui::App) {
    crate::telemetry::flush(Duration::from_secs(2));
    #[cfg(target_os = "macos")]
    if let Err(error) = crate::platform::windows::run_requested_restart() {
        crate::telemetry::capture_operational_error(
            "app_restart",
            Some("relaunch"),
            &error.to_string(),
            None,
            None,
        );
        tracing::error!(%error, "the app could not relaunch");
    }
    crate::platform::terminate::drained();
    if !crate::platform::terminate::reply(true) {
        cx.quit();
    }
}

#[cfg(test)]
mod quit_capture_tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    #[gpui::test]
    fn quit_waits_through_a_slow_finalize_then_exits(cx: &mut gpui::TestAppContext) {
        // Finalizing for 45 s, longer than the old 30 s limit that reopened the app.
        let polls = Rc::new(Cell::new(0_u32));
        let settled = Rc::new(Cell::new(None));
        let (counted, done) = (polls.clone(), settled.clone());
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                let phase = || {
                    counted.set(counted.get() + 1);
                    if counted.get() < 900 {
                        Phase::Finalizing
                    } else {
                        Phase::Idle
                    }
                };
                done.set(Some(capture_settled(Ok(()), phase, cx).await.is_ok()));
            })
            .detach();
        });
        for _ in 0..1000 {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
        }
        assert_eq!(settled.get(), Some(true));
        assert_eq!(polls.get(), 900);
    }

    #[gpui::test]
    fn a_failed_stop_still_ends_the_wait(cx: &mut gpui::TestAppContext) {
        let settled = Rc::new(Cell::new(None));
        let done = settled.clone();
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                let stopped = Err(ServiceError::Closed);
                done.set(Some(
                    capture_settled(stopped, || Phase::Finalizing, cx)
                        .await
                        .is_err(),
                ));
            })
            .detach();
        });
        cx.run_until_parked();
        assert_eq!(settled.get(), Some(true));
    }
}

#[cfg(test)]
mod attachment_pause_tests {
    use std::{io::Cursor, path::PathBuf, sync::mpsc, time::Duration};

    use desktop_runtime::{CancellationToken, Profile, RuntimeHandle, RuntimeState, ServiceError};
    use futures::channel::oneshot;

    use super::*;

    struct PauseTestApp {
        _profile: tempfile::TempDir,
        runtime: RuntimeHandle,
        session_id: SessionId,
        vault: PathBuf,
        app_entity: Entity<ApplicationView>,
    }

    fn start_pause_test_app(cx: &mut gpui::TestAppContext) -> PauseTestApp {
        crate::platform::os::go_headless();
        cx.executor().allow_parking();
        let profile = tempfile::tempdir().unwrap();
        let (runtime, ready) = crate::runtime_bridge::start(Profile {
            database: profile.path().join("library.sqlite"),
        })
        .unwrap();
        let mut state = runtime.state();
        while matches!(*state.borrow_and_update(), RuntimeState::Starting) {
            futures::executor::block_on(state.changed()).unwrap();
        }
        futures::executor::block_on(
            runtime
                .submit(|services| async move {
                    sqlx::query("INSERT INTO app_settings (id, value_json) VALUES (?, 'false')")
                        .bind(crate::product::onboarding::NEEDED_KEY)
                        .execute(services.db.pool())
                        .await
                        .map(|_| ())
                        .map_err(|error| ServiceError::Failed(error.to_string().into()))
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        let created = futures::executor::block_on(
            runtime
                .create_note("Pause barrier note".into())
                .unwrap()
                .receive(),
        )
        .unwrap();
        let session_id = created.summary.id;

        cx.update(crate::ui::theme::UiFonts::init);
        let root_path = profile.path().to_path_buf();
        let rt = runtime.clone();
        let window = cx.add_window(|window, cx| {
            ApplicationView::new(
                rt,
                ready,
                crate::launch::Storage {
                    channel: None,
                    root: root_path.clone(),
                    database_dir: root_path.clone(),
                    pointer: Some(root_path.join("storage.json")),
                },
                window,
                cx,
            )
        });
        let app_entity = window.update(cx, |_, _, cx| cx.entity()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !cx.read(|cx| app_entity.read(cx).native_ready()) {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for ApplicationView native_ready"
            );
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }

        let vault = cx.read(|cx| app_entity.read(cx).editor_vault.clone());
        PauseTestApp {
            _profile: profile,
            runtime,
            session_id,
            vault,
            app_entity,
        }
    }

    #[gpui::test]
    fn pause_writers_blocks_and_drains_attachment_imports_held_before_first_vault_write(
        cx: &mut gpui::TestAppContext,
    ) {
        let PauseTestApp {
            _profile,
            runtime,
            session_id,
            vault,
            app_entity,
        } = start_pause_test_app(cx);
        let service = crate::editor::AttachmentService::new(runtime.clone(), vault.clone());

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (import_done_tx, mut import_done_rx) = oneshot::channel();
        let held_service = service.clone();
        let held_session = session_id.clone();
        cx.spawn(async move |_| {
            let result = held_service
                .import_reader_for_test(
                    held_session,
                    "held.bin".into(),
                    Box::new(move || {
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv();
                        Ok(Box::new(Cursor::new(b"should-not-write".to_vec())))
                    }),
                )
                .await;
            let _ = import_done_tx.send(result);
        })
        .detach();
        cx.run_until_parked();
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("import worker should start before first vault write");

        // File copying runs outside the sequential DB queue, so unrelated reads still proceed.
        let count: i64 = futures::executor::block_on(
            runtime
                .read(CancellationToken::new(), |services| async move {
                    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
                        .fetch_one(services.db.pool())
                        .await
                        .unwrap())
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        assert!(count >= 1);

        let pause = cx.update(|cx| app_entity.update(cx, |app, cx| app.pause_writers(cx)));
        let (pause_done_tx, mut pause_done_rx) = oneshot::channel();
        cx.spawn(async move |_| {
            let _ = pause_done_tx.send(pause.await);
        })
        .detach();
        cx.run_until_parked();

        // New imports are immediately refused while writers are paused.
        assert!(
            futures::executor::block_on(service.import_bytes(
                session_id.clone(),
                "late.txt".into(),
                b"blocked".to_vec(),
            ))
            .is_err()
        );

        // `pause_writers` must remain blocked while the admitted import worker is still held.
        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            pause_done_rx.try_recv().unwrap().is_none(),
            "pause_writers must not finish while an admitted import worker is still active"
        );

        // Releasing the worker lets it observe pause cancellation and drain cleanly.
        release_tx.send(()).unwrap();
        let drain_deadline = std::time::Instant::now() + Duration::from_secs(5);
        let pause_result = loop {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
            if let Some(result) = pause_done_rx.try_recv().unwrap() {
                break result;
            }
            assert!(
                std::time::Instant::now() < drain_deadline,
                "timed out waiting for pause_writers to drain"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        pause_result.unwrap();
        let import_result = loop {
            cx.run_until_parked();
            if let Some(result) = import_done_rx.try_recv().unwrap() {
                break result;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(import_result.is_err());

        let attachments_dir = takeaway_fs_sync_core::FsSyncCore::new(vault)
            .resolve_session_dir(session_id.0.as_ref())
            .unwrap()
            .join("attachments");
        assert!(
            !attachments_dir.exists()
                || std::fs::read_dir(&attachments_dir)
                    .unwrap()
                    .next()
                    .is_none(),
            "cancelled import must not write files into the vault"
        );
        let row_count: i64 = futures::executor::block_on(
            runtime
                .read(CancellationToken::new(), |services| async move {
                    Ok(
                        sqlx::query_scalar("SELECT COUNT(*) FROM session_attachments")
                            .fetch_one(services.db.pool())
                            .await
                            .unwrap(),
                    )
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        assert_eq!(row_count, 0);

        // Resuming writers re-enables attachment imports.
        cx.update(|cx| app_entity.update(cx, |app, cx| app.resume_writers(cx)));
        let imported = futures::executor::block_on(service.import_bytes(
            session_id,
            "after-resume.txt".into(),
            b"resumed".to_vec(),
        ))
        .unwrap();
        assert_eq!(imported.size, 7);

        let _ = futures::executor::block_on(runtime.shutdown());
    }

    #[gpui::test]
    fn pause_writers_removes_staged_attachment_file_when_cancelled_before_metadata_commit(
        cx: &mut gpui::TestAppContext,
    ) {
        let PauseTestApp {
            _profile,
            runtime,
            session_id,
            vault,
            app_entity,
        } = start_pause_test_app(cx);
        let service = crate::editor::AttachmentService::new(runtime.clone(), vault.clone());

        let (staged_tx, staged_rx) = mpsc::channel::<PathBuf>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let (import_done_tx, mut import_done_rx) = oneshot::channel();
        let held_service = service.clone();
        let held_session = session_id.clone();
        cx.spawn(async move |_| {
            let result = held_service
                .import_bytes_with_stage_barrier_for_test(
                    held_session,
                    "staged.bin".into(),
                    b"copied-before-pause".to_vec(),
                    staged_tx,
                    release_rx,
                )
                .await;
            let _ = import_done_tx.send(result);
        })
        .detach();
        cx.run_until_parked();

        let staged_path = staged_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("import worker should stage file in vault before barrier");
        assert!(
            staged_path.is_file(),
            "staged file must exist in the vault before pause_writers cancels metadata commit"
        );

        let pause = cx.update(|cx| app_entity.update(cx, |app, cx| app.pause_writers(cx)));
        let (pause_done_tx, mut pause_done_rx) = oneshot::channel();
        cx.spawn(async move |_| {
            let _ = pause_done_tx.send(pause.await);
        })
        .detach();
        cx.run_until_parked();

        // `pause_writers` must wait until the staged import cancels and removes its staged file.
        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            pause_done_rx.try_recv().unwrap().is_none(),
            "pause_writers must not finish before post-copy staged-file cleanup completes"
        );

        release_tx.send(()).unwrap();
        let drain_deadline = std::time::Instant::now() + Duration::from_secs(5);
        let pause_result = loop {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
            if let Some(result) = pause_done_rx.try_recv().unwrap() {
                break result;
            }
            assert!(
                std::time::Instant::now() < drain_deadline,
                "timed out waiting for pause_writers to drain post-copy cleanup"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        pause_result.unwrap();
        let import_result = loop {
            cx.run_until_parked();
            if let Some(result) = import_done_rx.try_recv().unwrap() {
                break result;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(import_result.is_err());
        assert!(
            !staged_path.exists(),
            "post-copy pause cancellation must remove the staged vault file"
        );

        let attachments_dir = takeaway_fs_sync_core::FsSyncCore::new(vault)
            .resolve_session_dir(session_id.0.as_ref())
            .unwrap()
            .join("attachments");
        assert!(
            !attachments_dir.exists()
                || std::fs::read_dir(&attachments_dir)
                    .unwrap()
                    .next()
                    .is_none(),
            "vault attachments directory must remain empty after post-copy pause cleanup"
        );
        let row_count: i64 = futures::executor::block_on(
            runtime
                .read(CancellationToken::new(), |services| async move {
                    Ok(
                        sqlx::query_scalar("SELECT COUNT(*) FROM session_attachments")
                            .fetch_one(services.db.pool())
                            .await
                            .unwrap(),
                    )
                })
                .unwrap()
                .receive(),
        )
        .unwrap();
        assert_eq!(row_count, 0);

        let _ = futures::executor::block_on(runtime.shutdown());
    }

    #[gpui::test]
    fn pause_writers_fails_recoverably_when_stalled_import_cannot_drain(
        cx: &mut gpui::TestAppContext,
    ) {
        let PauseTestApp {
            _profile,
            runtime,
            session_id,
            vault,
            app_entity,
        } = start_pause_test_app(cx);
        let service = crate::editor::AttachmentService::new(runtime.clone(), vault.clone());

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let held_service = service.clone();
        let held_session = session_id.clone();
        cx.spawn(async move |_| {
            let _ = held_service
                .import_reader_for_test(
                    held_session,
                    "stalled.bin".into(),
                    Box::new(move || {
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv();
                        Ok(Box::new(Cursor::new(b"stalled-source".to_vec())))
                    }),
                )
                .await;
        })
        .detach();
        cx.run_until_parked();
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stalled import worker should enter reader");

        let host_effects = cx.read(|cx| Arc::clone(&app_entity.read(cx).host_effects));
        let (pause_done_tx, mut pause_done_rx) = oneshot::channel();
        cx.spawn(async move |_| {
            let result = crate::product::local::HostEffects::pause_writers(&*host_effects).await;
            let _ = pause_done_tx.send(result);
        })
        .detach();
        cx.run_until_parked();

        assert!(
            cx.read(|cx| app_entity.read(cx).writers_paused),
            "HostCommand::Pause must enter paused state before waiting for import drain"
        );
        cx.executor().advance_clock(Duration::from_secs(11));
        cx.run_until_parked();
        let pause_result = pause_done_rx.try_recv().unwrap().expect(
            "HostCommand::Pause must time out instead of hanging forever on a stalled import",
        );
        assert!(pause_result.is_err());

        // HostCommand::Pause automatically resumes writers on drain timeout without manual recovery.
        assert!(
            !cx.read(|cx| app_entity.read(cx).writers_paused),
            "HostCommand::Pause must automatically clear writers_paused when drain fails"
        );
        let recovered = futures::executor::block_on(service.import_bytes(
            session_id,
            "recovered.txt".into(),
            b"ok".to_vec(),
        ));
        assert!(recovered.is_ok());

        let _ = release_tx.send(());
        let _ = futures::executor::block_on(runtime.shutdown());
    }
}
