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
            HostEffects, LocalServices,
            calendar::CalendarService,
            developers::DeveloperTools,
            failure,
            models::{EngineResources, ModelService},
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
                takeaway_local_model::LocalModel::GgufLlm(_) => ("llm", "local"),
                _ => ("stt", "takeaway"),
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
    host: Arc<NativeHost>,
}

impl gpui::Global for PlatformAccount {}

impl PlatformAccount {
    /// Reloads who is signed in and their plan.
    pub fn refresh(&self) -> BoxFuture<'static, Result<()>> {
        let platform = self.platform.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            runtime
                .service(move |_| async move { platform.refresh_account().await })?
                .receive()
                .await
        })
    }

    /// Whether an Outlook calendar is connected, or offered at all.
    pub fn outlook(&self) -> BoxFuture<'static, Result<crate::product::platform::OutlookCalendar>> {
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

    /// Opens checkout or the billing portal in the browser.
    pub fn billing(&self, checkout: bool) -> BoxFuture<'static, Result<()>> {
        let work = self.perform(if checkout {
            Action::Checkout
        } else {
            Action::BillingPortal
        });
        Box::pin(async move { work.await.map(|_| ()) })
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
                    Action::Checkout | Action::BillingPortal => {
                        let path = if action == Action::Checkout {
                            "/billing/checkout?app=takeaway"
                        } else {
                            "/billing/portal?app=takeaway"
                        };
                        let url = platform
                            .config
                            .issuer
                            .join(path)
                            .map_err(|_| failure("Invalid billing address"))?;
                        host.open_url(url).await?;
                        if action == Action::Checkout {
                            // Payment lands through a webhook, so watch the plan for a few minutes.
                            let plan = |account: crate::product::account::Account| {
                                account.claims.map(|claims| (claims.plan, claims.status))
                            };
                            let before = plan(platform.account());
                            tokio::spawn(async move {
                                for _ in 0..10 {
                                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                                    if platform.refresh_account().await.is_ok()
                                        && plan(platform.account()) != before
                                    {
                                        break;
                                    }
                                }
                            });
                        }
                        Ok(())
                    }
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
        // A channel run uses the channel's secure store, so the secrets already saved are found
        // in place.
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
        crate::product::local::webhooks::use_secure_store(store.clone());
        let platform_account = match platform::Config::from_env(storage.channel) {
            Some(config) => {
                let store = store.clone();
                let platform = runtime
                    .service(move |_| async move { Ok(Platform::new(config, store).await) })?
                    .receive()
                    .await?;
                Some(PlatformAccount {
                    platform,
                    runtime: runtime.clone(),
                    host: host.clone(),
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
            ModelService::new(
                profile.join("models"),
                EngineResources {
                    llama_server: executable("llama-server"),
                },
            )
            .with_capture_active(Arc::new(move || {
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
            device_fingerprint: takeaway_host::fingerprint(),
            cloud: Arc::new(move || {
                let account = provider_account.clone();
                Box::pin(async move {
                    let account = account.ok_or_else(|| failure("Sign in to continue"))?;
                    let platform = account.platform.clone();
                    account
                        .runtime
                        .service(move |_| async move { platform.provider_access().await })?
                        .receive()
                        .await
                }) as BoxFuture<'static, Result<CloudAccess>>
            }),
            local: Arc::new(move |request| {
                let models = model_service.clone();
                let runtime = model_runtime.clone();
                Box::pin(async move {
                    runtime
                        .service(move |services| async move {
                            if let Some(path) = request.file {
                                if !path.is_file() {
                                    return Err(failure(
                                        "The selected local model file does not exist",
                                    ));
                                }
                                return Ok(path.to_string_lossy().into_owned());
                            }
                            let model = ModelService::resolve(&request.model)?;
                            let cancel = services.shutdown_requested.clone();
                            if request.batch {
                                models.batch(model, cancel).await
                            } else {
                                models.start(model, cancel).await
                            }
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
                                    takeaway_local_model::SoniqoModel::ParakeetStreaming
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
        let stop_models = models.clone();
        runtime
            .register_shutdown(
                desktop_runtime::ShutdownPhase::StopServices,
                Box::new(move || Box::pin(async move { stop_models.stop().await })),
            )?
            .receive()
            .await?;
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
