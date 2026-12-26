use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use desktop_runtime::{Result, RuntimeHandle, ServiceError};
use futures::{
    SinkExt,
    channel::{mpsc, oneshot},
    future::BoxFuture,
};
use serde_json::json;

use crate::{
    launch::Storage,
    meeting::{
        MeetingServices,
        config::{CloudAccess, ProviderServices},
    },
    platform::permissions::NativePermissions,
    product::{
        host::NativeHost,
        local::{
            HostEffects, LocalServices, calendar::CalendarService, developers::DeveloperTools,
            failure, models::ModelService,
        },
        platform::{self, Platform},
        secure_store::{ChannelStore, KeyringStore, SecureStore},
        services::{
            Action, Mutation, Outcome, Panel, ProductServices, Request, Surface,
            UnavailableServices,
        },
    },
};

const SANDBOX_IDENTIFIER: &str = "ai.theconveniencestore.takeaway.gpui.sandbox";

pub enum HostCommand {
    Flush(oneshot::Sender<Result<()>>),
    Pause(oneshot::Sender<Result<()>>),
    Resume(oneshot::Sender<Result<()>>),
    Relaunch(oneshot::Sender<Result<()>>),
}

pub struct Effects {
    sender: mpsc::Sender<HostCommand>,
    runtime: RuntimeHandle,
    capture: Mutex<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
}

impl Effects {
    pub fn channel(runtime: RuntimeHandle) -> (Arc<Self>, mpsc::Receiver<HostCommand>) {
        let (sender, receiver) = mpsc::channel(8);
        (
            Arc::new(Self {
                sender,
                runtime,
                capture: Mutex::new(None),
            }),
            receiver,
        )
    }

    pub fn attach(&self, services: &MeetingServices) {
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(services.capture.active_probe());
    }

    pub fn is_capturing(&self) -> bool {
        let Ok(capture) = self.capture.lock() else {
            // Treat a poisoned lock conservatively as active so destructive model actions stay blocked.
            return true;
        };
        capture.as_ref().is_some_and(|probe| probe())
    }

    fn idle(&self) -> Result<()> {
        drop(self.capture.lock().map_err(failure)?);
        if self.is_capturing() {
            return Err(failure("Finish the recording before changing models"));
        }
        Ok(())
    }

    fn request(
        &self,
        command: fn(oneshot::Sender<Result<()>>) -> HostCommand,
    ) -> BoxFuture<'static, Result<()>> {
        let mut sender = self.sender.clone();
        Box::pin(async move {
            let (reply, receive) = oneshot::channel();
            sender
                .send(command(reply))
                .await
                .map_err(|_| ServiceError::Closed)?;
            receive.await.map_err(|_| ServiceError::Closed)?
        })
    }
}

impl HostEffects for Effects {
    fn flush_drafts(&self) -> BoxFuture<'static, Result<()>> {
        self.request(HostCommand::Flush)
    }
    fn pause_writers(&self) -> BoxFuture<'static, Result<()>> {
        self.request(HostCommand::Pause)
    }
    fn resume_writers(&self) -> BoxFuture<'static, Result<()>> {
        self.request(HostCommand::Resume)
    }
    fn relaunch(&self) -> BoxFuture<'static, Result<()>> {
        self.request(HostCommand::Relaunch)
    }

    fn use_model(
        &self,
        model: takeaway_local_model::LocalModel,
        _: String,
    ) -> BoxFuture<'static, Result<()>> {
        let idle = self.idle();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            idle?;
            let (kind, provider) = match &model {
                takeaway_local_model::LocalModel::Soniqo(_) => ("stt", "soniqo"),
                takeaway_local_model::LocalModel::AppleSpeech(_) => ("stt", "apple_speech"),
            };
            runtime.submit(move |services| async move {
                let statements = [
                    (format!("current_{kind}_provider"), provider.to_owned()),
                    (format!("current_{kind}_model"), model.cli_name().to_owned()),
                ].into_iter().map(|(key, value)| takeaway_db_execute::TransactionStatement {
                    sql: "INSERT INTO app_settings (id,value_json,updated_at) VALUES (?,?,strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO UPDATE SET value_json=excluded.value_json,updated_at=excluded.updated_at".into(),
                    params: vec![json!(key), json!(json!(value).to_string())], expected_rows_affected: Some(1),
                }).collect();
                services.executor.execute_transaction(statements).await.map_err(failure)?;
                Ok(())
            })?.receive().await
        })
    }
}

/// The platform sign-in with what it needs to run: the runtime for network work and the host to
/// open the browser.
#[derive(Clone)]
pub struct PlatformAccount {
    pub platform: Arc<Platform>,
    runtime: RuntimeHandle,
    /// The runtime's executor, for plan reads that mustn't wait behind the service lane, where a
    /// sign-in can hold a slot for minutes.
    tokio: tokio::runtime::Handle,
    host: Arc<NativeHost>,
    /// The billing page last opened was checkout, not the portal.
    pub from_checkout: Arc<std::sync::atomic::AtomicBool>,
}

impl gpui::Global for PlatformAccount {}

impl PlatformAccount {
    /// A billing page was opened and the plan hasn't changed since.
    pub fn awaiting_plan(&self) -> bool {
        self.platform.checkout_pending().is_some()
    }

    /// Reloads who is signed in and their plan.
    pub fn refresh(&self) -> BoxFuture<'static, Result<()>> {
        let platform = self.platform.clone();
        let read = self
            .tokio
            .spawn(async move { platform.refresh_account().await });
        Box::pin(async move { read.await.map_err(|_| ServiceError::Closed)? })
    }

    /// Reloads the plan unless it was asked for within `within`.
    pub fn recheck(&self, within: std::time::Duration) -> BoxFuture<'static, Result<()>> {
        let platform = self.platform.clone();
        let read = self
            .tokio
            .spawn(async move { platform.refresh_if_older(within).await });
        Box::pin(async move { read.await.map_err(|_| ServiceError::Closed)? })
    }

    /// Runs "Add to Slack" until it is done or `cancel`'s sender is dropped. Off the service
    /// lane: the person may take minutes on Slack's page.
    pub fn add_to_slack(
        &self,
        cancel: tokio::sync::oneshot::Receiver<()>,
    ) -> BoxFuture<'static, Result<()>> {
        let platform = self.platform.clone();
        let host = self.host.clone();
        let task = self.tokio.spawn(async move {
            tokio::select! {
                result = platform.add_to_slack(|url| host.open_url(url)) => result,
                _ = cancel => Ok(()),
            }
        });
        Box::pin(async move { task.await.map_err(|_| ServiceError::Closed)? })
    }

    /// Opens the page that adds a work or school email. The next return to the app reads the
    /// plan again, so a grown trial shows.
    pub fn grow_trial(&self) -> BoxFuture<'static, Result<()>> {
        let platform = self.platform.clone();
        let host = self.host.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            runtime
                .service(move |_| async move {
                    host.open_url(platform.grow_url()?).await?;
                    platform.recheck_on_return();
                    Ok(())
                })?
                .receive()
                .await
        })
    }

    /// Whether a Google Calendar is connected, or offered at all.
    pub fn google(&self) -> BoxFuture<'static, Result<crate::product::platform::GoogleCalendar>> {
        let platform = self.platform.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            runtime
                .service(move |_| async move { platform.google_calendar().await })?
                .receive()
                .await
        })
    }

    /// Whether an Outlook calendar is connected, or offered at all.
    pub fn outlook(&self) -> BoxFuture<'static, Result<crate::product::platform::OutlookCalendar>> {
        if !crate::product::local::calendar::OUTLOOK_CALENDAR {
            return Box::pin(async { Ok(crate::product::platform::OutlookCalendar::Unavailable) });
        }
        let platform = self.platform.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            runtime
                .service(move |_| async move { platform.outlook_calendar().await })?
                .receive()
                .await
        })
    }

    /// The referral link and counts, off the UI thread.
    pub fn referral(&self) -> BoxFuture<'static, Result<crate::product::platform::Referral>> {
        let platform = self.platform.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            runtime
                .service(move |_| async move { platform.referral().await })?
                .receive()
                .await
        })
    }

    /// Sends invite emails, off the UI thread.
    pub fn invite(
        &self,
        emails: Vec<String>,
    ) -> BoxFuture<'static, Result<crate::product::platform::InviteResult>> {
        let platform = self.platform.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            runtime
                .service(move |_| async move { platform.invite(emails).await })?
                .receive()
                .await
        })
    }

    /// Files a problem report for the signed-in account, off the UI thread.
    pub fn file_report(
        &self,
        report: crate::telemetry::ProblemReportBody,
    ) -> BoxFuture<'static, Result<()>> {
        let platform = self.platform.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            runtime
                .service(move |_| async move { platform.file_report(&report).await })?
                .receive()
                .await
        })
    }

    pub fn scope(&self) -> crate::product::services::Scope {
        crate::product::services::Scope {
            account_id: self.platform.account_id(),
            ..Default::default()
        }
    }

    /// Signs in through the browser.
    pub fn sign_in(&self) -> BoxFuture<'static, Result<()>> {
        let work = self.perform(Action::SignIn);
        Box::pin(async move { work.await.map(|_| ()) })
    }

    /// Opens checkout or the billing portal in the browser. Straight to the browser, not on the
    /// runtime's service lane, where a sign-in can hold a slot for minutes.
    pub fn billing(&self, checkout: bool) -> BoxFuture<'static, Result<()>> {
        let path = if checkout {
            "/billing/checkout?app=takeaway"
        } else {
            "/billing/portal?app=takeaway"
        };
        let url = self
            .platform
            .config
            .issuer
            .join(path)
            .map_err(|_| failure("Invalid billing address"));
        let (platform, host) = (self.platform.clone(), self.host.clone());
        let from_checkout = self.from_checkout.clone();
        Box::pin(async move {
            host.open_url(url?).await?;
            // Coming back to the app reads the plan again, even inside the recheck window.
            from_checkout.store(checkout, std::sync::atomic::Ordering::Relaxed);
            platform.checkout_opened();
            Ok(())
        })
    }

    fn perform(&self, action: Action) -> BoxFuture<'static, Result<Outcome>> {
        self.perform_with(action, None)
    }

    fn perform_with(
        &self,
        action: Action,
        provider: Option<&'static str>,
    ) -> BoxFuture<'static, Result<Outcome>> {
        let this = self.clone();
        if matches!(action, Action::Checkout | Action::BillingPortal) {
            let open = self.billing(action == Action::Checkout);
            return Box::pin(async move {
                open.await?;
                Ok(Outcome::IdentityChanged(this.scope()))
            });
        }
        Box::pin(async move {
            let platform = this.platform.clone();
            let host = this.host.clone();
            let work = this.runtime.service(move |services| async move {
                match action {
                    Action::SignIn => {
                        let sign_in = platform.sign_in(provider, |url| host.open_url(url));
                        tokio::select! {
                            result = sign_in => result,
                            _ = services.shutdown_requested.cancelled() => Err(ServiceError::Cancelled),
                        }
                    }
                    Action::SignOut => platform.sign_out().await,
                    Action::RefreshAccount => platform.refresh_account().await,
                    _ => Err(failure("This isn't available yet.")),
                }
            })?;
            work.receive().await?;
            Ok(Outcome::IdentityChanged(this.scope()))
        })
    }
}

impl ProductServices for PlatformAccount {
    fn load(&self, surface: Surface, _: Request) -> BoxFuture<'static, Result<Panel>> {
        Box::pin(async move { Err(ServiceError::Unsupported(surface.missing_service().into())) })
    }
    fn perform(
        &self,
        surface: Surface,
        _: Request,
        mutation: Mutation,
    ) -> BoxFuture<'static, Result<Outcome>> {
        if surface != Surface::Account {
            return Box::pin(async move {
                Err(ServiceError::Unsupported(surface.missing_service().into()))
            });
        }
        // The sign-in target names a provider to go straight to.
        let provider = match mutation.operation.target_id.as_deref() {
            Some("google") => Some("google"),
            Some("github") => Some("github"),
            _ => None,
        };
        self.perform_with(mutation.operation.action, provider)
    }
}

pub struct NativeServices {
    pub local: Arc<LocalServices>,
    /// Sign-in and plan through the platform, when its addresses are configured.
    pub account: Option<PlatformAccount>,
    pub providers: ProviderServices,
}

impl NativeServices {
    pub async fn new(
        runtime: RuntimeHandle,
        storage: Storage,
        effects: Arc<Effects>,
        host: Arc<NativeHost>,
    ) -> Result<Self> {
        let profile = storage.root;
        // A channel run finds the secrets already saved in the channel's secure store.
        let (identifier, store): (&str, Arc<dyn SecureStore>) = match storage.channel {
            Some(channel) => (
                channel.identifier(),
                Arc::new(ChannelStore::keyring(channel.identifier())),
            ),
            None => (
                SANDBOX_IDENTIFIER,
                Arc::new(KeyringStore::new(
                    "ai.theconveniencestore.takeaway.gpui.sandbox.secure-store",
                )),
            ),
        };
        // The store is process-wide; in tests the webhook tests install an in-memory one, and the
        // real Keychain must never be reached from a test run.
        #[cfg(not(test))]
        crate::product::local::use_secure_store(store.clone());
        let platform_account = match platform::Config::from_env(storage.channel) {
            Some(mut config) => {
                // Every process of the channel shares this folder and its stored session.
                // shortcut: sandbox profiles share one store across folders, fine for dev only.
                config.session_lock = Some(profile.join("platform-session.lock"));
                let store = store.clone();
                let (platform, tokio) = runtime
                    .service(move |_| async move {
                        Ok((
                            Platform::new(config, store).await,
                            tokio::runtime::Handle::current(),
                        ))
                    })?
                    .receive()
                    .await?;
                Some(PlatformAccount {
                    platform,
                    runtime: runtime.clone(),
                    tokio,
                    host: host.clone(),
                    from_checkout: Default::default(),
                })
            }
            None => None,
        };
        if let Some(host) = platform_account
            .as_ref()
            .and_then(|account| account.platform.config.api.host_str())
        {
            speech_client::set_takeaway_api_host(host);
        }
        // Hosted speech and the hosted model go to Takeaway's own API.
        let api = platform_account
            .as_ref()
            .map(|account| account.platform.config.api.to_string())
            .unwrap_or_default();
        let resources = crate::platform::package::Resources::current();
        let executable = |name| {
            resources
                .as_ref()
                .map(|resources| resources.executable(name))
                .unwrap_or_default()
        };
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or_else(|| failure("No home directory configured"))?;
        let capture_effects = Arc::downgrade(&effects);
        let models = Arc::new(
            ModelService::default().with_capture_active(Arc::new(move || {
                capture_effects
                    .upgrade()
                    .is_some_and(|effects| effects.is_capturing())
            })),
        );
        let model_runtime = runtime.clone();
        let model_service = models.clone();
        let on_device_runtime = runtime.clone();
        let on_device_models = models.clone();
        let provider_account = platform_account.clone();
        let providers = ProviderServices {
            runtime: runtime.clone(),
            api_url: api,
            cloud: Arc::new(move || {
                let account = provider_account.clone();
                Box::pin(async move {
                    let account = account.ok_or_else(|| {
                        desktop_runtime::ServiceError::SignedOut("Sign in to continue".into())
                    })?;
                    // With no stored sign-in there is nothing to check, so don't queue for a
                    // runtime service slot to find that out.
                    if account.platform.signed_out() && !account.platform.account().stored_sign_in {
                        return Err(desktop_runtime::ServiceError::SignedOut(
                            "Sign in to continue".into(),
                        ));
                    }
                    let platform = account.platform.clone();
                    // A token the hosted server just refused is renewed past, not handed back.
                    let refused = crate::meeting::hosted::take_refused();
                    account
                        .runtime
                        .service(move |_| async move {
                            platform.provider_access_refusing(refused.as_deref()).await
                        })?
                        .receive()
                        .await
                }) as BoxFuture<'static, Result<CloudAccess>>
            }),
            local: Arc::new(move |request| {
                let models = model_service.clone();
                let runtime = model_runtime.clone();
                Box::pin(async move {
                    runtime
                        .service(move |_| async move {
                            if let Some(path) = request.file {
                                if !path.is_file() {
                                    return Err(failure(
                                        "The selected local model file does not exist",
                                    ));
                                }
                                return Ok(path.to_string_lossy().into_owned());
                            }
                            models.start(ModelService::resolve(&request.model)?).await
                        })?
                        .receive()
                        .await
                })
            }),
            on_device: Arc::new(move || {
                let runtime = on_device_runtime.clone();
                let models = on_device_models.clone();
                Box::pin(async move {
                    let result = async {
                        runtime
                            .service(move |_| async move {
                                let soniqo_available =
                                    takeaway_local_model::SoniqoModel::ParakeetBatch
                                        .is_available_on_current_platform();
                                let apple_speech_available = tokio::task::spawn_blocking(|| {
                                    takeaway_transcribe_speechanalyzer::AppleSpeechModel::Default
                                        .is_available_on_current_platform()
                                })
                                .await
                                .unwrap_or(false);
                                let mut installed_stt_models = std::collections::BTreeSet::new();
                                for model in ModelService::registry() {
                                    if matches!(
                                        model,
                                        takeaway_local_model::LocalModel::Soniqo(_)
                                            | takeaway_local_model::LocalModel::AppleSpeech(_)
                                    ) && models
                                        .state(model.clone())
                                        .await
                                        .is_ok_and(|state| state.installed)
                                    {
                                        installed_stt_models.insert(model.cli_name().to_owned());
                                    }
                                }
                                let apple_foundation_unavailable =
                                    match crate::meeting::foundation::availability().await {
                                        crate::meeting::foundation::Availability::Available => None,
                                        crate::meeting::foundation::Availability::Unavailable(
                                            reason,
                                        ) => Some(reason),
                                    };
                                Ok(crate::meeting::config::OnDeviceStatus {
                                    soniqo_available,
                                    apple_speech_available,
                                    installed_stt_models,
                                    apple_foundation_unavailable,
                                })
                            })?
                            .receive()
                            .await
                    }
                    .await;
                    result.unwrap_or_default()
                })
            }),
            secret: crate::meeting::config::keyring_secrets(identifier.into()),
            secret_write: crate::meeting::config::keyring_writer(identifier.into()),
        };
        let local = Arc::new(LocalServices {
            runtime,
            account: match &platform_account {
                Some(account) => Arc::new(account.clone()),
                None => Arc::new(UnavailableServices),
            },
            host: effects,
            permissions: NativePermissions::new(Arc::new(takeaway_audio_actual::ActualAudio)),
            models,
            calendar: match &platform_account {
                Some(account) => CalendarService::new().with_google(account.platform.clone()),
                None => CalendarService::new(),
            },
            developers: DeveloperTools {
                // The sidecar binary, beside the app's executable.
                bundled_cli: executable("takeaway-cli"),
                home,
                command_name: crate::platform::package::channel()
                    .map_or("takeaway", takeaway_desktop_identity::Channel::executable),
                version: crate::platform::package::VERSION,
            },
            storage_root: profile,
            database_dir: storage.database_dir.clone(),
            storage_pointer: storage.pointer,
        });
        Ok(Self {
            local,
            account: platform_account,
            providers,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use desktop_runtime::{Profile, Result, RuntimeHandle};
    use futures::future::BoxFuture;
    use zeroize::Zeroizing;

    use crate::product::{host::NativeHost, platform, secure_store::SecureStore};

    struct NoStore;

    impl SecureStore for NoStore {
        fn read(&self, _: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
            Box::pin(async { Ok(None) })
        }
        fn write(&self, _: String, _: Zeroizing<String>) -> BoxFuture<'static, Result<()>> {
            Box::pin(async { Ok(()) })
        }
        fn remove(&self, _: String) -> BoxFuture<'static, Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn account(cx: &mut gpui::TestAppContext) -> (super::PlatformAccount, tempfile::TempDir) {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("workspace.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let tokio = futures::executor::block_on(
            runtime
                .service(|_| async { Ok(tokio::runtime::Handle::current()) })
                .unwrap()
                .receive(),
        )
        .unwrap();
        let config = platform::Config {
            issuer: "https://signin.example.com".parse().unwrap(),
            api: "https://api.example.com".parse().unwrap(),
            audience: String::new(),
            client_id: "test",
            session_lock: None,
        };
        let platform =
            futures::executor::block_on(platform::Platform::new(config, Arc::new(NoStore)));
        let host = cx.update(NativeHost::install);
        let account = super::PlatformAccount {
            platform,
            runtime,
            tokio,
            host,
            from_checkout: Default::default(),
        };
        (account, directory)
    }

    #[gpui::test]
    fn checkout_opens_while_the_service_lane_is_full(cx: &mut gpui::TestAppContext) {
        let (account, _directory) = account(cx);
        // A sign-in waiting on the browser and stuck cleanup hold every slot and the queue.
        let mut held = Vec::new();
        while let Ok(reply) = account
            .runtime
            .service(|_| futures::future::pending::<Result<()>>())
        {
            held.push(reply);
        }
        assert!(!held.is_empty());
        let open = cx.background_executor.spawn(account.billing(true));
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://signin.example.com/billing/checkout?app=takeaway")
        );
        futures::executor::block_on(open).unwrap();
        // Reading the plan back doesn't wait for the lane either.
        futures::executor::block_on(account.refresh()).unwrap();
        futures::executor::block_on(account.recheck(std::time::Duration::ZERO)).unwrap();
    }

    #[gpui::test]
    fn coming_back_from_the_billing_portal_reads_the_plan_too(cx: &mut gpui::TestAppContext) {
        let (account, _directory) = account(cx);
        assert!(!account.awaiting_plan());
        let open = cx.background_executor.spawn(account.billing(false));
        cx.run_until_parked();
        futures::executor::block_on(open).unwrap();
        assert!(account.awaiting_plan());
    }

    #[gpui::test]
    fn coming_back_with_the_plan_unchanged_says_it_is_updating(cx: &mut gpui::TestAppContext) {
        use crate::product::account::{PlanNotice, plan_notice, watch_plan_on_return};
        let (account, _directory) = account(cx);
        cx.update(|cx| cx.set_global(account.clone()));
        cx.update(watch_plan_on_return);
        assert_eq!(
            cx.update(|cx| plan_notice(cx)),
            None,
            "no billing page was opened"
        );
        let open = cx.background_executor.spawn(account.billing(true));
        cx.run_until_parked();
        futures::executor::block_on(open).unwrap();
        cx.update(watch_plan_on_return);
        assert_eq!(cx.update(|cx| plan_notice(cx)), Some(PlanNotice::Updating));

        let open = cx.background_executor.spawn(account.billing(false));
        cx.run_until_parked();
        futures::executor::block_on(open).unwrap();
        cx.update(watch_plan_on_return);
        assert_eq!(cx.update(|cx| plan_notice(cx)), None, "the portal is quiet");
    }

    #[gpui::test]
    fn every_checkout_button_sends_a_canceled_plan_still_running_to_the_portal(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::product::account;
        let (platform_account, _directory) = account(cx);
        let ending = account::Claims {
            plan: "light".into(),
            status: "canceled".into(),
            period_end: Some(account::now() + 86_400),
            ..account::Claims::default()
        };
        cx.update(|cx| {
            cx.set_global(platform_account);
            cx.set_global(account::Account {
                claims: Some(ending),
                ..account::Account::default()
            });
            account::open_checkout(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://signin.example.com/billing/portal?app=takeaway")
        );
    }
}
