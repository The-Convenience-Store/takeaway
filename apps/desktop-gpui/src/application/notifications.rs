//! The sidebar toast registry: at most one
//! app notice at a time, the first whose condition holds and that the user has not dismissed.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{Context, SharedString, Window};
use serde_json::{Value, json};

use super::{ApplicationView, toasts};
use crate::{
    contracts::ProductRoute,
    platform::tray::UpdateMenu,
    product::{
        local::models::{ModelState, SpeechModelStage},
        settings::{self, Snapshot},
    },
};
use takeaway_local_model::LocalModel;

const DISMISSALS_KEY: &str = "gpui_toast_dismissals";
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

#[derive(Default)]
pub(super) struct Notifications {
    preferences: Option<Arc<Snapshot>>,
    /// The notice on screen: its toast id and presentation.
    shown: Option<(String, String)>,
    session_dismissed: HashSet<String>,
    /// Permanent dismissals and day snoozes; `None` until read.
    stored: Option<Stored>,
    update_failed: bool,
    downloading: bool,
    downloads: Vec<(String, u8)>,
    speech_model: SpeechModelTracker,
}

/// Tracks the on-device speech model the note follows. Each state poll is tied to the model
/// and generation it was started for, so a reply from an old model is dropped when the choice
/// changes, and a model-service revision drops the cached installed state.
#[derive(Default, Debug, PartialEq, Eq)]
struct SpeechModelTracker {
    key: String,
    installed: Option<bool>,
    polling: bool,
    revision: u64,
    generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum SpeechModelNotice {
    Clear,
    Show(LocalModel, SpeechModelStage),
}

#[derive(Debug, PartialEq, Eq)]
struct SpeechModelStep {
    clear_notice: bool,
    poll: Option<(LocalModel, u64)>,
}

impl SpeechModelTracker {
    fn sync(
        &mut self,
        selected: &str,
        unfinished: Option<&LocalModel>,
        revision: u64,
    ) -> SpeechModelStep {
        let selected_local =
            (selected.starts_with("soniqo-") || selected == "apple-speech").then_some(selected);
        let target = selected_local
            .map(str::to_owned)
            .or_else(|| unfinished.map(|model| model.cli_name().to_owned()));
        if self.revision != revision {
            self.revision = revision;
            self.installed = None;
            self.generation = self.generation.wrapping_add(1);
        }
        let Some(target) = target else {
            if !self.key.is_empty() || self.installed.is_some() {
                self.key.clear();
                self.installed = None;
                self.generation = self.generation.wrapping_add(1);
            }
            return SpeechModelStep {
                clear_notice: true,
                poll: None,
            };
        };
        let mut clear_notice = false;
        if self.key != target {
            self.key = target.clone();
            self.installed = None;
            self.generation = self.generation.wrapping_add(1);
            clear_notice = true;
        }
        if self.installed == Some(true) || self.polling {
            return SpeechModelStep {
                clear_notice,
                poll: None,
            };
        }
        let Ok(model) = crate::product::local::models::ModelService::resolve(&target) else {
            return SpeechModelStep {
                clear_notice,
                poll: None,
            };
        };
        self.polling = true;
        SpeechModelStep {
            clear_notice,
            poll: Some((model, self.generation)),
        }
    }

    fn apply_result(
        &mut self,
        model: &LocalModel,
        generation: u64,
        state: Option<&ModelState>,
    ) -> Option<SpeechModelNotice> {
        self.polling = false;
        if self.key != model.cli_name() || self.generation != generation {
            return None;
        }
        let state = state?;
        if state.installed {
            self.installed = Some(true);
            Some(SpeechModelNotice::Clear)
        } else if state.unavailable.is_some() {
            Some(SpeechModelNotice::Clear)
        } else {
            let stage = SpeechModelStage::from_state(model, state);
            if stage == SpeechModelStage::Ready {
                Some(SpeechModelNotice::Clear)
            } else {
                Some(SpeechModelNotice::Show(model.clone(), stage))
            }
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq)]
struct Stored {
    dismissed: Vec<String>,
    snoozed: HashMap<String, i64>,
}

impl Stored {
    fn decode(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            dismissed: value["dismissed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect(),
            snoozed: value["snoozed"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(id, until)| Some((id.clone(), until.as_i64()?)))
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lifecycle {
    /// Shown while its condition holds; no Dismiss button.
    Condition,
    Session,
    Day,
    Permanent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    SignIn,
    Download,
    Install,
    ChoosePlan,
}

#[derive(Clone, Debug, PartialEq)]
struct Notice {
    id: String,
    dismissal: String,
    message: String,
    locale: &'static str,
    detail: Option<String>,
    action: Option<(crate::i18n::LocalizedText, Act)>,
    lifecycle: Lifecycle,
    error: bool,
    loading: bool,
    logo: bool,
}

impl Notice {
    fn new(
        id: impl Into<String>,
        message: impl Into<String>,
        locale: &'static str,
        lifecycle: Lifecycle,
    ) -> Self {
        let id = id.into();
        Self {
            dismissal: id.clone(),
            id,
            message: message.into(),
            locale,
            detail: None,
            action: None,
            lifecycle,
            error: false,
            loading: false,
            logo: false,
        }
    }

    fn presentation(&self) -> String {
        let (action_label, action_locale) = self
            .action
            .map(|(label, _)| (label.text, label.locale))
            .unwrap_or_default();
        format!(
            "{}:{}:{}:{}:{}:{}:{}:{}",
            self.id,
            self.message,
            self.locale,
            self.detail.as_deref().unwrap_or_default(),
            self.error,
            self.loading,
            action_label,
            action_locale,
        )
    }
}

struct Inputs<'a> {
    /// `None` when hosted sign-in is not configured.
    signed_in: Option<bool>,
    /// Signed in, transcribing through Takeaway, and no hours left.
    out_of_hours: bool,
    live: bool,
    downloads: &'a [(String, u8)],
    update: &'a UpdateMenu,
    /// Restart was chosen; the update actions are hidden while it installs.
    installing: bool,
    locale: &'static str,
}

/// The update toast over the lifecycle's update state.
fn update_notice(update: &UpdateMenu, installing: bool, locale: &str) -> Option<Notice> {
    Some(match update {
        UpdateMenu::CheckForUpdate => return None,
        UpdateMenu::RestartToApply(version) => {
            let (message, msg_locale) = crate::i18n::tf_resolved_for(
                locale,
                "Takeaway {0} is ready to install",
                &[("0", version.as_ref())],
            );
            Notice {
                action: (!installing)
                    .then_some((crate::i18n::t_resolved_for(locale, "Restart"), Act::Install)),
                ..Notice::new(
                    format!("desktop-update:{version}:ready"),
                    message,
                    msg_locale,
                    Lifecycle::Session,
                )
            }
        }
        UpdateMenu::Downloading(version, percent) => {
            let progress = percent
                .map(|percent| format!(" ({percent}%)"))
                .unwrap_or_default();
            let (message, msg_locale) = crate::i18n::tf_resolved_for(
                locale,
                "Downloading Takeaway {0}{progress}",
                &[("0", version.as_ref()), ("progress", &progress)],
            );
            Notice {
                loading: true,
                ..Notice::new(
                    format!("desktop-update:{version}:downloading"),
                    message,
                    msg_locale,
                    Lifecycle::Session,
                )
            }
        }
        UpdateMenu::Failed(version, message) => {
            let (text, msg_locale) = if message.is_empty() {
                let resolved = crate::i18n::t_resolved_for(locale, "The update download failed");
                (resolved.text.to_owned(), resolved.locale)
            } else {
                (message.to_string(), crate::i18n::SOURCE_LOCALE)
            };
            Notice {
                action: (!installing)
                    .then_some((crate::i18n::t_resolved_for(locale, "Retry"), Act::Download)),
                error: true,
                ..Notice::new(
                    format!("desktop-update:{version}:failed"),
                    text,
                    msg_locale,
                    Lifecycle::Session,
                )
            }
        }
        UpdateMenu::Available(version) => {
            let (message, msg_locale) = crate::i18n::tf_resolved_for(
                locale,
                "Takeaway {0} is available",
                &[("0", version.as_ref())],
            );
            Notice {
                action: Some((
                    crate::i18n::t_resolved_for(locale, "Download"),
                    Act::Download,
                )),
                ..Notice::new(
                    format!("desktop-update:{version}:available"),
                    message,
                    msg_locale,
                    Lifecycle::Day,
                )
            }
        }
    })
}

/// The notices whose condition holds, in priority order.
fn registry(inputs: &Inputs) -> Vec<Notice> {
    let locale = inputs.locale;
    let signed_out = inputs.signed_in == Some(false);
    let mut notices = Vec::new();
    if !inputs.downloads.is_empty() {
        let single = inputs.downloads.len() == 1;
        let (message, msg_locale) = if single {
            crate::i18n::tf_resolved_for(
                locale,
                "Downloading {downloadingModel}",
                &[("downloadingModel", &inputs.downloads[0].0)],
            )
        } else {
            let count = inputs.downloads.len().to_string();
            crate::i18n::tf_resolved_for(locale, "Downloading {0} models", &[("0", &count)])
        };
        notices.push(Notice {
            detail: Some(
                inputs
                    .downloads
                    .iter()
                    .map(|(name, percent)| {
                        if single {
                            format!("{percent}%")
                        } else {
                            format!("{name}: {percent}%")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            loading: true,
            ..Notice::new("downloading-model", message, msg_locale, Lifecycle::Session)
        });
    }
    // Never show update prompts mid-meeting; they resurface after.
    if let Some(update) =
        update_notice(inputs.update, inputs.installing, locale).filter(|_| !inputs.live)
    {
        notices.push(update);
    }
    if inputs.out_of_hours {
        let message = crate::i18n::t_resolved_for(locale, "You're out of hours");
        notices.push(Notice {
            action: Some((
                crate::i18n::t_resolved_for(locale, "Choose a plan"),
                Act::ChoosePlan,
            )),
            ..Notice::new("out-of-hours", message.text, message.locale, Lifecycle::Day)
        });
    }
    if signed_out {
        let message = crate::i18n::t_resolved_for(locale, "Sign in to get transcripts and notes");
        notices.push(Notice {
            dismissal: "auth-promotion".into(),
            action: Some((crate::i18n::t_resolved_for(locale, "Sign in"), Act::SignIn)),
            logo: true,
            ..Notice::new(
                "sign-in-benefits",
                message.text,
                message.locale,
                Lifecycle::Permanent,
            )
        });
    }
    notices
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

impl Notifications {
    /// "Automatically install updates", on unless turned off; `None` until preferences load.
    pub(super) fn automatic_updates(&self) -> Option<bool> {
        let preferences = self.preferences.as_ref()?;
        Some(
            preferences
                .get("automatic_updates")
                .and_then(|setting| setting.value.as_bool())
                .unwrap_or(true),
        )
    }

    fn dismissed(&self, notice: &Notice, now: i64) -> bool {
        let Some(stored) = &self.stored else {
            // Persisted dismissals are still loading.
            return notice.lifecycle != Lifecycle::Condition;
        };
        match notice.lifecycle {
            Lifecycle::Condition => false,
            Lifecycle::Permanent => stored.dismissed.contains(&notice.dismissal),
            Lifecycle::Day if stored.snoozed.get(&notice.dismissal) > Some(&now) => true,
            _ => self.session_dismissed.contains(&notice.dismissal),
        }
    }

    fn current(&self, notices: Vec<Notice>, now: i64) -> Option<Notice> {
        notices
            .into_iter()
            .find(|notice| !self.dismissed(notice, now))
    }

    /// The `floating_bar_enabled` setting, on by default.
    pub(super) fn floating_bar_enabled(&self) -> bool {
        self.preferences
            .as_ref()
            .and_then(|snapshot| snapshot.get("floating_bar_enabled"))
            .and_then(|setting| setting.value.as_bool())
            .unwrap_or(true)
    }
}

fn choice<'a>(snapshot: &'a Snapshot, key: &str) -> &'a str {
    snapshot
        .get(key)
        .and_then(|setting| setting.value.as_str())
        .unwrap_or_default()
}

impl ApplicationView {
    pub(super) fn watch_preferences(&mut self, cx: &mut Context<Self>) {
        let reply = settings::watch(&self.runtime);
        let runtime = self.runtime.clone();
        self.preferences_task = Some(cx.spawn(async move |this, cx| {
            let stored =
                crate::product::local::data::setting_value(&runtime, DISMISSALS_KEY.into()).await;
            let stored = Stored::decode(stored.ok().flatten().as_ref());
            let _ = this.update(cx, |this, _| this.notifications.stored = Some(stored));
            let result = async { reply?.receive().await }.await;
            let mut watch = match result {
                Ok(watch) => watch,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| this.status(&error.to_string(), cx));
                    return;
                }
            };
            // Notices wait half a second after launch.
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            loop {
                while let Ok(error) = watch.errors.try_recv() {
                    let _ = this.update(cx, |this, cx| this.status(&error.to_string(), cx));
                }
                if let Some(error) = watch.terminal_error() {
                    let _ = this.update(cx, |this, cx| this.status(&error.to_string(), cx));
                    break;
                }
                let rows = watch.snapshots.borrow_and_update().rows.clone();
                let snapshot = cx
                    .background_executor()
                    .spawn(async move { settings::decode(&rows).map(Arc::new) })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        match snapshot {
                            Ok(snapshot) => {
                                let use_24_hour_time = snapshot
                                    .get("use_24_hour_time")
                                    .and_then(|setting| setting.value.as_bool())
                                    .unwrap_or(false);
                                let timezone = choice(&snapshot, "timezone").parse().ok();
                                let show_folder = snapshot
                                    .get("sidebar_show_folder")
                                    .and_then(|setting| setting.value.as_bool())
                                    .unwrap_or(true);
                                let show_tags = snapshot
                                    .get("sidebar_show_tags")
                                    .and_then(|setting| setting.value.as_bool())
                                    .unwrap_or(false);
                                let week_start = crate::workspace::calendar::week_start(
                                    choice(&snapshot, "week_start"),
                                    crate::product::locale::system_time_locale().as_deref(),
                                );
                                this.workspace.update(cx, |workspace, cx| {
                                    workspace.set_timeline_clock(use_24_hour_time, timezone, cx);
                                    workspace.set_timeline_metadata(show_folder, show_tags, cx);
                                    workspace.set_calendar_week_start(week_start, cx);
                                    workspace.set_floating_bar_enabled(
                                        snapshot
                                            .get("floating_bar_enabled")
                                            .and_then(|setting| setting.value.as_bool())
                                            .unwrap_or(true),
                                        cx,
                                    );
                                    workspace.set_llm_provider(
                                        choice(&snapshot, "current_llm_provider"),
                                        choice(&snapshot, "current_llm_model"),
                                        cx,
                                    );
                                });
                                crate::telemetry::apply_consent(&snapshot);
                                crate::telemetry::sync_settings_properties(&snapshot);
                                this.automation.update(cx, |automation, _| {
                                    automation.set_preferences(snapshot.clone())
                                });
                                this.schedule_preferences(snapshot.clone(), cx);
                                this.notifications.preferences = Some(snapshot);
                                this.sync_floating_bar(cx);
                            }
                            Err(error) => {
                                this.notifications.preferences = None;
                                this.status(&error.to_string(), cx);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                if watch.snapshots.changed().await.is_err() {
                    break;
                }
            }
            let _ = watch.unsubscribe().await;
        }));
    }

    /// Model download percentages have no event; the host tick redraws when they move.
    pub(super) fn poll_downloads(&mut self, cx: &mut Context<Self>) {
        let mut downloads = self
            .native
            .as_ref()
            .map(|native| native.local.models.active_downloads())
            .unwrap_or_default();
        // The speaker model downloads during a local run, so it shows like a speech model.
        if let Some(percent) =
            takeaway_asset_download::progress_percent(&takeaway_pyannote_local::segmentation::ASSET)
        {
            downloads.push((crate::i18n::t("Speaker labels", cx).to_string(), percent));
            downloads.sort();
        }
        if downloads != self.notifications.downloads {
            self.notifications.downloads = downloads;
            cx.notify();
        }
        self.poll_speech_model(cx);
    }

    /// Follows an on-device speech model download until it is installed, updating the note's
    /// progress or failure line.
    fn poll_speech_model(&mut self, cx: &mut Context<Self>) {
        let Some((models, runtime)) = self
            .native
            .as_ref()
            .map(|native| (native.local.models.clone(), native.local.runtime.clone()))
        else {
            return;
        };
        let selected = self
            .notifications
            .preferences
            .as_ref()
            .map(|prefs| choice(prefs, "current_stt_model").to_owned())
            .unwrap_or_default();
        let unfinished = models.unfinished_download();
        let step =
            self.notifications
                .speech_model
                .sync(&selected, unfinished.as_ref(), models.revision());
        if step.clear_notice {
            crate::product::local::models::clear_speech_model_notice(cx);
        }
        let Some((model, generation)) = step.poll else {
            return;
        };
        let model_for_state = model.clone();
        cx.spawn(async move |this, cx| {
            let state = match runtime
                .service(move |_| async move { models.state(model_for_state).await })
            {
                Ok(reply) => reply.receive().await.ok(),
                Err(_) => None,
            };
            let _ = this.update(cx, |this, cx| {
                let notice = this.notifications.speech_model.apply_result(
                    &model,
                    generation,
                    state.as_ref(),
                );
                match notice {
                    Some(SpeechModelNotice::Clear) => {
                        crate::product::local::models::clear_speech_model_notice(cx);
                    }
                    Some(SpeechModelNotice::Show(model, stage)) => {
                        crate::product::local::models::set_speech_model_notice(model, stage, cx);
                    }
                    None => {}
                }
            });
        })
        .detach();
    }

    /// The registry's notice for the current state; `None` before preferences load and while
    /// onboarding, quitting or updating.
    fn notice(&mut self, cx: &mut Context<Self>) -> Option<Notice> {
        if self.closing || self.writers_paused {
            return None;
        }
        self.notifications.preferences.as_ref()?;
        let product = self.product.as_ref().map(|product| product.read(cx));
        if product.is_some_and(|product| {
            matches!(
                product.route,
                ProductRoute::Onboarding | ProductRoute::SignIn
            )
        }) {
            return None;
        }
        let cloud = self
            .native
            .as_ref()
            .is_some_and(|native| native.account.is_some());
        let account = cx
            .try_global::<crate::product::account::Account>()
            .filter(|_| cloud);
        // A kept sign-in whose account can't load offline is still signed in.
        let signed_in = account.map(|account| account.signed_in() || account.stored_sign_in);
        let hosted = self
            .notifications
            .preferences
            .as_ref()
            .is_some_and(|snapshot| {
                matches!(choice(snapshot, "current_stt_provider"), "" | "takeaway")
            });
        let out_of_hours = hosted
            && account.is_some_and(|account| {
                account.signed_in()
                    && account
                        .claims
                        .as_ref()
                        .is_some_and(|claims| !claims.has(crate::product::account::TRANSCRIPTION))
            });
        let downloads = self.notifications.downloads.clone();
        let update = self.update_menu();
        // Session dismissals of a failed update or a finished download do not outlive them.
        let failed = matches!(update, UpdateMenu::Failed(..));
        if self.notifications.update_failed && !failed {
            self.notifications
                .session_dismissed
                .retain(|id| !id.ends_with(":failed"));
        }
        self.notifications.update_failed = failed;
        if self.notifications.downloading && downloads.is_empty() {
            self.notifications
                .session_dismissed
                .remove("downloading-model");
        }
        self.notifications.downloading = !downloads.is_empty();
        let notices = registry(&Inputs {
            signed_in,
            out_of_hours,
            live: self.meeting_live(),
            downloads: &downloads,
            update: &update,
            installing: self.update_installing(),
            locale: crate::i18n::current_locale(cx),
        });
        self.notifications.current(notices, now_ms())
    }

    /// Shows, replaces or removes the registry's toast after a render that changed it.
    pub(super) fn sync_notice(&mut self, window: &Window, cx: &mut Context<Self>) {
        let notice = self.notice(cx);
        let presentation = notice.as_ref().map(Notice::presentation);
        if self.notifications.shown.as_ref().map(|(_, shown)| shown) == presentation.as_ref() {
            return;
        }
        let previous = self.notifications.shown.take();
        self.notifications.shown = notice
            .as_ref()
            .zip(presentation)
            .map(|(notice, presentation)| (notice.id.clone(), presentation));
        cx.defer_in(window, move |this, _, cx| {
            if let Some((id, _)) = previous
                && notice.as_ref().is_none_or(|notice| notice.id != id)
            {
                toasts::dismiss(&id, cx);
            }
            if let Some(notice) = notice {
                toasts::show(this.notice_toast(notice, cx), cx);
            }
        });
    }

    fn notice_toast(&self, notice: Notice, cx: &mut Context<Self>) -> toasts::Toast {
        let view = cx.entity().downgrade();
        let mut toast = if notice.loading {
            toasts::Toast::loading(notice.message.clone())
        } else if notice.error {
            toasts::Toast::error(notice.message.clone())
        } else {
            toasts::Toast::info(notice.message.clone()).sticky()
        }
        .id(SharedString::from(notice.id.clone()))
        .locale(notice.locale)
        .dismissible(notice.lifecycle != Lifecycle::Condition);
        if let Some(detail) = notice.detail.clone() {
            toast = toast.description(detail);
        }
        if notice.logo {
            toast = toast.image("product/TakeawayIcon.png");
        }
        if let Some((label, act)) = notice.action {
            let view = view.clone();
            toast = toast.localized_action(label, move |_, cx| {
                let _ = view.update(cx, |this, cx| this.notice_action(act, cx));
            });
        }
        toast.on_dismiss(move |_, cx| {
            let _ = view.update(cx, |this, cx| this.dismiss_notice(&notice, cx));
        })
    }

    fn notice_action(&mut self, act: Act, cx: &mut Context<Self>) {
        match act {
            Act::SignIn => {
                if let Some(account) = self
                    .native
                    .as_ref()
                    .and_then(|native| native.account.clone())
                {
                    cx.spawn(async move |this, cx| {
                        if let Err(error) = account.sign_in().await {
                            let _ = this.update(cx, |this, cx| this.status(&error.to_string(), cx));
                        }
                    })
                    .detach();
                }
            }
            Act::Download => self.download_update(false, cx),
            Act::Install => self.apply_update(false, cx),
            Act::ChoosePlan => crate::product::account::open_checkout(cx),
        }
    }

    fn dismiss_notice(&mut self, notice: &Notice, cx: &mut Context<Self>) {
        let stored = self.notifications.stored.get_or_insert_default();
        match notice.lifecycle {
            Lifecycle::Condition => return,
            Lifecycle::Session => {
                self.notifications
                    .session_dismissed
                    .insert(notice.dismissal.clone());
                return;
            }
            Lifecycle::Permanent if !stored.dismissed.contains(&notice.dismissal) => {
                stored.dismissed.push(notice.dismissal.clone())
            }
            Lifecycle::Permanent => return,
            Lifecycle::Day => {
                stored
                    .snoozed
                    .insert(notice.dismissal.clone(), now_ms() + DAY_MS);
            }
        }
        let value = json!({"dismissed": stored.dismissed, "snoozed": stored.snoozed}).to_string();
        let reply = self.runtime.submit(move |services| async move {
            services
                .executor
                .execute(
                    "INSERT INTO app_settings (id, value_json, updated_at) VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at".into(),
                    vec![json!(DISMISSALS_KEY), json!(value)],
                )
                .await
                .map(|_| ())
                .map_err(|error| desktop_runtime::ServiceError::Failed(error.to_string().into()))
        });
        cx.spawn(async move |this, cx| {
            if let Err(error) = async { reply?.receive().await }.await {
                let _ = this.update(cx, |this, cx| this.status(&error.to_string(), cx));
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs<'a>() -> Inputs<'a> {
        Inputs {
            signed_in: None,
            out_of_hours: false,
            live: false,
            downloads: &[],
            update: &UpdateMenu::CheckForUpdate,
            installing: false,
            locale: crate::i18n::SOURCE_LOCALE,
        }
    }

    fn ids(notices: &[Notice]) -> Vec<&str> {
        notices.iter().map(|notice| notice.id.as_str()).collect()
    }

    #[test]
    fn registry_orders_notices_and_honors_auth_tabs_meetings_and_dismissals() {
        // No setup prompts: hosted is assumed, and other providers live in Settings.
        assert!(registry(&inputs()).is_empty());
        assert!(
            registry(&Inputs {
                signed_in: Some(true),
                ..inputs()
            })
            .is_empty()
        );
        let out_of_hours = Inputs {
            signed_in: Some(true),
            out_of_hours: true,
            ..inputs()
        };
        assert_eq!(ids(&registry(&out_of_hours)), ["out-of-hours"]);
        assert_eq!(
            registry(&out_of_hours)[0].action,
            Some((
                crate::i18n::LocalizedText::english("Choose a plan"),
                Act::ChoosePlan
            ))
        );
        let signed_out = Inputs {
            signed_in: Some(false),
            ..inputs()
        };
        assert_eq!(ids(&registry(&signed_out)), ["sign-in-benefits"]);
        let update = UpdateMenu::Available("1.2.0".into());
        let downloads = [("Parakeet".to_owned(), 40)];
        let busy = Inputs {
            signed_in: Some(false),
            downloads: &downloads,
            update: &update,
            ..inputs()
        };
        assert_eq!(
            ids(&registry(&busy)),
            [
                "downloading-model",
                "desktop-update:1.2.0:available",
                "sign-in-benefits"
            ]
        );
        assert_eq!(registry(&busy)[0].message, "Downloading Parakeet");
        let live = Inputs {
            live: true,
            downloads: &[],
            ..busy
        };
        assert_eq!(ids(&registry(&live)), ["sign-in-benefits"]);

        let mut notifications = Notifications::default();
        let now = now_ms();
        let notices = registry(&Inputs {
            update: &update,
            ..signed_out
        });
        assert_eq!(
            notifications
                .current(notices.clone(), now)
                .map(|notice| notice.id),
            None,
            "persistent notices wait for stored dismissals"
        );
        notifications.stored = Some(Stored {
            dismissed: vec!["auth-promotion".into()],
            snoozed: HashMap::from([("desktop-update:1.2.0:available".into(), now + DAY_MS)]),
        });
        assert_eq!(
            notifications
                .current(notices.clone(), now)
                .map(|notice| notice.id),
            None
        );
        notifications.stored = Some(Stored::default());
        assert_eq!(
            notifications.current(notices, now).map(|notice| notice.id),
            Some("desktop-update:1.2.0:available".into())
        );
        assert_eq!(
            Stored::decode(Some(
                &json!({"dismissed": ["auth-promotion"], "snoozed": {"a": 5}})
            )),
            Stored {
                dismissed: vec!["auth-promotion".into()],
                snoozed: HashMap::from([("a".into(), 5)]),
            }
        );
    }

    #[test]
    fn update_toast_follows_the_lifecycle_update_state() {
        let notice = |update: UpdateMenu, installing| {
            update_notice(&update, installing, crate::i18n::SOURCE_LOCALE)
        };
        assert_eq!(notice(UpdateMenu::CheckForUpdate, false), None);
        let downloading = notice(UpdateMenu::Downloading("1.2.0".into(), Some(58)), false).unwrap();
        assert_eq!(downloading.message, "Downloading Takeaway 1.2.0 (58%)");
        assert!(downloading.loading && downloading.action.is_none());
        let ready = notice(UpdateMenu::RestartToApply("1.2.0".into()), false).unwrap();
        assert_eq!(
            ready.action,
            Some((crate::i18n::LocalizedText::english("Restart"), Act::Install))
        );
        let installing = notice(UpdateMenu::RestartToApply("1.2.0".into()), true).unwrap();
        assert_eq!(installing.action, None);
        let failed = notice(UpdateMenu::Failed("1.2.0".into(), "".into()), false).unwrap();
        assert_eq!(
            (failed.message.as_str(), failed.action, failed.error),
            (
                "The update download failed",
                Some((crate::i18n::LocalizedText::english("Retry"), Act::Download)),
                true
            )
        );
    }

    fn model_state(
        model: &LocalModel,
        installed: bool,
        progress: Option<crate::product::local::models::DownloadStatus>,
    ) -> ModelState {
        ModelState {
            model: model.clone(),
            installed,
            in_use: false,
            progress,
            unavailable: None,
        }
    }

    #[test]
    fn switching_from_a_failed_local_model_to_cloud_clears_its_error() {
        use crate::product::local::models::{DownloadStatus, ModelService};

        let model = LocalModel::Soniqo(takeaway_local_model::SoniqoModel::ParakeetBatch);
        let models = ModelService::default();
        models
            .record_progress_for_test(model.clone(), DownloadStatus::Failed("offline".to_owned()));
        let mut tracker = SpeechModelTracker::default();
        let selected = model.cli_name();
        let step = tracker.sync(selected, None, models.revision());
        let (polled, generation) = step.poll.expect("follows the selected local model");
        let failed = model_state(
            &model,
            false,
            Some(DownloadStatus::Failed("offline".to_owned())),
        );
        assert!(matches!(
            tracker.apply_result(&polled, generation, Some(&failed)),
            Some(SpeechModelNotice::Show(_, SpeechModelStage::Failed))
        ));

        // Switching to cloud abandons the failed download: no active download or selected
        // local model remains, so the old error line and polling stop.
        let unfinished = models.unfinished_download();
        let step = tracker.sync("cloud", unfinished.as_ref(), models.revision());
        assert!(
            step.poll.is_none(),
            "switching to cloud must not keep polling the failed local model"
        );
        assert!(step.clear_notice, "the old error line is cleared");
        assert!(tracker.key.is_empty());
        assert_eq!(tracker.installed, None);
    }

    #[test]
    fn a_poll_from_the_previous_model_is_ignored_and_the_new_model_polls() {
        use crate::product::local::models::DownloadStatus;

        let first = LocalModel::Soniqo(takeaway_local_model::SoniqoModel::ParakeetBatch);
        let second = LocalModel::AppleSpeech(takeaway_local_model::AppleSpeechModel::Default);
        let mut tracker = SpeechModelTracker::default();
        let step = tracker.sync(first.cli_name(), None, 0);
        let (first_model, first_generation) = step.poll.expect("polls the selected model");

        // The choice changes while the first model's state poll is in flight.
        let step = tracker.sync(second.cli_name(), None, 0);
        assert!(step.poll.is_none(), "the first poll is still in flight");
        assert!(step.clear_notice);
        assert_eq!(tracker.key, second.cli_name());

        // The old model answers installed: it must not mark the new model installed.
        let installed = model_state(&first, true, None);
        assert_eq!(
            tracker.apply_result(&first_model, first_generation, Some(&installed)),
            None
        );
        assert_eq!(tracker.installed, None);
        assert_eq!(tracker.key, second.cli_name());

        // The next tick polls the newly selected model and shows its progress.
        let step = tracker.sync(second.cli_name(), None, 0);
        let (second_model, second_generation) = step
            .poll
            .expect("the new model polls once the old reply is ignored");
        assert_eq!(second_model, second);
        let downloading = model_state(&second, false, Some(DownloadStatus::Downloading(40)));
        assert!(matches!(
            tracker.apply_result(&second_model, second_generation, Some(&downloading)),
            Some(SpeechModelNotice::Show(
                _,
                SpeechModelStage::Downloading { percent: 40, .. }
            ))
        ));
    }

    #[test]
    fn deleting_and_redownloading_the_selected_model_polls_again() {
        use crate::product::local::models::DownloadStatus;

        let model = LocalModel::Soniqo(takeaway_local_model::SoniqoModel::ParakeetBatch);
        let selected = model.cli_name();
        let mut tracker = SpeechModelTracker::default();
        let step = tracker.sync(selected, None, 1);
        let (polled, generation) = step.poll.expect("polls the selected installed model");
        let installed = model_state(&model, true, None);
        assert_eq!(
            tracker.apply_result(&polled, generation, Some(&installed)),
            Some(SpeechModelNotice::Clear)
        );
        assert_eq!(tracker.installed, Some(true));

        // While nothing changes, the cached installed state avoids polling again.
        let step = tracker.sync(selected, None, 1);
        assert!(step.poll.is_none());
        assert_eq!(tracker.installed, Some(true));

        // Deleting the model bumps the service revision: the cache drops and state is polled.
        let step = tracker.sync(selected, None, 2);
        let (polled, generation) = step
            .poll
            .expect("deleting the model invalidates the installed cache");
        // Re-downloading bumps it again while that poll is in flight.
        let step = tracker.sync(selected, None, 3);
        assert!(step.poll.is_none());
        assert_eq!(
            tracker.apply_result(&polled, generation, Some(&installed)),
            None,
            "the poll started before the re-download is stale"
        );

        // The re-download's progress and failure are shown again, with Retry.
        let step = tracker.sync(selected, None, 3);
        let (polled, generation) = step.poll.expect("polls the re-downloaded model");
        let downloading = model_state(&model, false, Some(DownloadStatus::Downloading(25)));
        assert!(matches!(
            tracker.apply_result(&polled, generation, Some(&downloading)),
            Some(SpeechModelNotice::Show(
                _,
                SpeechModelStage::Downloading { percent: 25, .. }
            ))
        ));
        let step = tracker.sync(selected, None, 3);
        let (polled, generation) = step
            .poll
            .expect("polls while the download is not installed");
        let failed = model_state(
            &model,
            false,
            Some(DownloadStatus::Failed("offline".to_owned())),
        );
        assert!(matches!(
            tracker.apply_result(&polled, generation, Some(&failed)),
            Some(SpeechModelNotice::Show(_, SpeechModelStage::Failed))
        ));
    }
}
