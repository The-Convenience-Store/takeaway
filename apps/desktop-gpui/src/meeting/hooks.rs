//! User-configured capture lifecycle hooks (`takeaway-hooks`).
//!
//! Reads `"hooks"` from `<vault_base>/settings.json` on each trigger so edits take effect without
//! restarting. A hook only runs after the person allows it; "Always allow" remembers that one
//! command and trigger in the app's private data folder, never in the vault. App Store builds skip hooks
//! entirely because the sandbox forbids launching arbitrary user commands.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{AnyElement, App, Window, div, prelude::*, px};
use takeaway_desktop_identity::Channel;
use takeaway_hooks::{
    AfterListeningStoppedArgs, BeforeListeningStartedArgs, HookEvent, HookResult, HooksConfig,
};

use crate::ui::{
    a11y::Accessible,
    theme::{MEDIUM, monospace_font, radius, theme},
};

const APP_STORE_IDENTIFIER: &str = "ai.theconveniencestore.takeaway.desktop";
const DEV_IDENTIFIER: &str = "ai.theconveniencestore.takeaway.dev";
static NEXT_PROMPT_ID: AtomicU64 = AtomicU64::new(1);

fn next_prompt_id() -> u64 {
    NEXT_PROMPT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookDecision {
    Deny,
    AllowOnce,
    AlwaysAllow,
}

struct ConsentPrompt {
    id: u64,
    trigger: String,
    command: String,
    reply: oneshot::Sender<HookDecision>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConsentRequest {
    id: u64,
    trigger: String,
    command: String,
}

fn pending_prompts() -> &'static Mutex<VecDeque<ConsentPrompt>> {
    static PENDING: OnceLock<Mutex<VecDeque<ConsentPrompt>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(VecDeque::new()))
}

type PromptSender = Mutex<Option<(PathBuf, mpsc::UnboundedSender<ConsentPrompt>)>>;

fn prompt_sender() -> &'static PromptSender {
    static SENDER: OnceLock<PromptSender> = OnceLock::new();
    SENDER.get_or_init(|| Mutex::new(None))
}

/// Starts forwarding hook consent requests for `vault_base` to the app's windows.
pub fn install_consent_prompts(cx: &mut App, vault_base: &Path) {
    let (sender, mut receiver) = mpsc::unbounded::<ConsentPrompt>();
    pending_prompts()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear();
    *prompt_sender()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = Some((vault_base.to_path_buf(), sender));
    cx.spawn(async move |cx| {
        while let Some(prompt) = receiver.next().await {
            pending_prompts()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push_back(prompt);
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

fn current_request() -> Option<ConsentRequest> {
    pending_prompts()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .front()
        .map(|prompt| ConsentRequest {
            id: prompt.id,
            trigger: prompt.trigger.clone(),
            command: prompt.command.clone(),
        })
}

fn answer_consent(request_id: u64, decision: HookDecision, cx: &mut App) {
    if crate::application::lock::is_gated(cx) {
        return;
    }
    let prompt = {
        let mut pending = pending_prompts()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if pending.front().is_none_or(|prompt| prompt.id != request_id) {
            return;
        }
        pending.pop_front()
    };
    if let Some(prompt) = prompt {
        let _ = prompt.reply.send(decision);
        cx.refresh_windows();
    }
}

async fn prompt_hook_consent(vault_base: &Path, trigger: &str, command: &str) -> HookDecision {
    let sender = {
        let slot = prompt_sender()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match slot.as_ref() {
            Some((registered, sender)) if registered == vault_base => sender.clone(),
            _ => return HookDecision::Deny,
        }
    };
    let (reply, decision) = oneshot::channel();
    let prompt = ConsentPrompt {
        id: next_prompt_id(),
        trigger: trigger.to_owned(),
        command: command.to_owned(),
        reply,
    };
    if sender.unbounded_send(prompt).is_err() {
        return HookDecision::Deny;
    }
    decision.await.unwrap_or(HookDecision::Deny)
}

pub fn is_app_store_build() -> bool {
    let env_flag = option_env!("TAKEAWAY_APP_STORE")
        .is_some_and(|value| !value.is_empty() && value != "0" && value != "false");
    let sandboxed =
        cfg!(target_os = "macos") && std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some();
    let identifier = crate::platform::package::channel().map(Channel::identifier);
    env_flag || sandboxed || identifier == Some(APP_STORE_IDENTIFIER)
}

pub fn enabled() -> bool {
    enabled_for(
        is_app_store_build(),
        crate::platform::package::channel().map(Channel::identifier),
    )
}

fn enabled_for(app_store_build: bool, identifier: Option<&str>) -> bool {
    !app_store_build && identifier != Some(APP_STORE_IDENTIFIER)
}

fn app_identifier() -> String {
    crate::platform::package::channel()
        .map(Channel::identifier)
        .unwrap_or(DEV_IDENTIFIER)
        .to_owned()
}

pub fn load_config(vault_base: &Path) -> Result<HooksConfig, String> {
    let path = takeaway_storage::vault::compute_settings_path(vault_base);
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HooksConfig::empty());
        }
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    let settings: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| format!("invalid settings JSON at {}: {error}", path.display()))?;
    let Some(hooks_value) = settings.get("hooks").cloned() else {
        return Ok(HooksConfig::empty());
    };
    HooksConfig::from_value(hooks_value).map_err(|error| error.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HookConsent {
    trigger: String,
    command: String,
}

/// Where "Always allow" answers for one vault live: the app's private data folder, never the
/// vault. A vault can be synced, shared or copied along with its `hooks`, so a consent stored in
/// it could let a hook run without ever asking this person.
fn consent_root() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(std::env::temp_dir)
}

/// Where "Always allow" answers for one vault live under `base`, which is normally the app's
/// private data folder. Tests pass a temp dir so they never write into the person's real one.
fn consent_store_in(base: &Path, vault_base: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(vault_base.to_string_lossy().as_bytes());
    let name: String = digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    base.join(app_identifier())
        .join("hook-consents")
        .join(format!("{name}.json"))
}

fn load_consents(store: &Path) -> Vec<HookConsent> {
    let Ok(content) = std::fs::read_to_string(store) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(entries)) = serde_json::from_str(&content) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            Some(HookConsent {
                trigger: entry.get("trigger")?.as_str()?.to_owned(),
                command: entry.get("command")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

fn remember_consent(store: &Path, trigger: &str, command: &str) -> Result<(), String> {
    let mut entries = load_consents(store);
    let consent = HookConsent {
        trigger: trigger.to_owned(),
        command: command.to_owned(),
    };
    if !entries.contains(&consent) {
        entries.push(consent);
    }
    let list: Vec<_> = entries
        .iter()
        .map(|c| serde_json::json!({"trigger": c.trigger, "command": c.command}))
        .collect();
    if let Some(parent) = store.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(&list).map_err(|error| error.to_string())?;
    let temporary = store.with_extension("json.tmp");
    std::fs::write(&temporary, content)
        .map_err(|error| format!("failed to write {}: {error}", temporary.display()))?;
    if let Err(error) = std::fs::rename(&temporary, store) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("failed to replace {}: {error}", store.display()));
    }
    Ok(())
}

async fn authorize<F, Fut>(
    store: &Path,
    consents: &mut Vec<HookConsent>,
    trigger: &str,
    command: &str,
    ask: F,
) -> bool
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = HookDecision>,
{
    if consents
        .iter()
        .any(|consent| consent.trigger == trigger && consent.command == command)
    {
        return true;
    }
    match ask().await {
        HookDecision::Deny => false,
        HookDecision::AllowOnce => true,
        HookDecision::AlwaysAllow => {
            match remember_consent(store, trigger, command) {
                Ok(()) => consents.push(HookConsent {
                    trigger: trigger.to_owned(),
                    command: command.to_owned(),
                }),
                Err(error) => tracing::warn!(%error, "failed to save hook consent"),
            }
            true
        }
    }
}

fn trigger_phrase(trigger: &str) -> &'static str {
    match trigger {
        "afterListeningStopped" => "after this meeting ends",
        "beforeListeningStarted" => "before this meeting starts",
        "noteWritten" | "noteEnhanced" | "note.enhanced" | "note_enhanced" => {
            "when a note is written"
        }
        _ => "when this happens",
    }
}

/// The sheet asking whether a user hook may run, when one is waiting for an answer.
pub fn consent_sheet(window: &Window, cx: &App) -> Option<AnyElement> {
    // The request stays queued until the owner unlocks.
    if crate::application::lock::is_gated(cx) {
        return None;
    }
    let request = current_request()?;
    let request_id = request.id;
    let colors = theme(window);
    let title = crate::i18n::t_resolved("Run this hook?", cx);
    let phrase = crate::i18n::t_resolved(trigger_phrase(&request.trigger), cx);
    let (body, body_locale) = crate::i18n::tf_resolved(
        "A hook you added wants to run {trigger}.",
        &[("trigger", phrase.text)],
        cx,
    );
    let deny = crate::i18n::t_resolved("Don't allow", cx);
    let once = crate::i18n::t_resolved("Allow once", cx);
    let always = crate::i18n::t_resolved("Always allow", cx);
    let button = move |id: &'static str,
                       label: crate::i18n::LocalizedText,
                       style: u8,
                       decision: HookDecision| {
        div()
            .id(id)
            .a11y_button(label.text)
            .a11y_language(label.locale)
            .h(px(32.))
            .px_4()
            .rounded(radius::CONTROL)
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .line_height(px(16.))
            .font_weight(MEDIUM)
            .cursor_pointer()
            .child(label.text)
            .map(move |button| match style {
                0 => button
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .text_color(colors.destructive)
                    .hover(|style| style.bg(colors.accent)),
                1 => button
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .text_color(colors.foreground)
                    .hover(|style| style.bg(colors.accent)),
                _ => button
                    .bg(colors.primary)
                    .text_color(colors.primary_foreground)
                    .hover(|style| style.bg(colors.primary.opacity(0.9))),
            })
            .on_click(move |_, _, cx| answer_consent(request_id, decision, cx))
    };
    let sheet = crate::workspace::resource_list::glass_dialog(colors)
        .w(px(460.))
        .gap_3()
        .a11y_dialog(title.text)
        .child(
            div()
                .text_size(px(16.))
                .line_height(px(22.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title.text),
        )
        .child(
            div()
                .id("hook-consent-body")
                .a11y_text(body.clone())
                .a11y_language(body_locale)
                .text_sm()
                .line_height(px(20.))
                .child(body),
        )
        .child(
            div()
                .id("hook-consent-command")
                .a11y_text(request.command.clone())
                .px_3()
                .py_2()
                .rounded(radius::MD)
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .font_family(monospace_font(cx))
                .text_xs()
                .line_height(px(16.))
                .text_color(colors.foreground)
                .child(request.command),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap_2()
                .child(button("hook-consent-deny", deny, 0, HookDecision::Deny))
                .child(button(
                    "hook-consent-once",
                    once,
                    1,
                    HookDecision::AllowOnce,
                ))
                .child(button(
                    "hook-consent-always",
                    always,
                    2,
                    HookDecision::AlwaysAllow,
                )),
        );
    Some(crate::workspace::resource_list::modal(
        window,
        crate::i18n::locale_scope("hook-consent-locale", title.locale, sheet).into_any_element(),
    ))
}

async fn active_meeting_app() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        takeaway_detect::list_mic_using_apps()
            .ok()?
            .into_iter()
            .map(|app| app.id.trim().to_owned())
            .find(|id| !id.is_empty())
    })
    .await
    .ok()
    .flatten()
}

fn log_results(event: &'static str, results: &[HookResult]) {
    for result in results {
        if !result.success {
            tracing::warn!(
                event,
                command = %result.command,
                exit_code = ?result.exit_code,
                stderr = %result.stderr.trim(),
                "lifecycle hook failed"
            );
        }
    }
}

async fn load_configured(vault_base: &Path) -> Option<HooksConfig> {
    let vault = vault_base.to_path_buf();
    match tokio::task::spawn_blocking(move || load_config(&vault)).await {
        Ok(Ok(config)) => Some(config),
        Ok(Err(error)) => {
            tracing::warn!(%error, "failed to load hooks config");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "hooks config task failed");
            None
        }
    }
}

/// How long a hook may take before it is killed. Tests pass a longer wait on a loaded machine.
const HOOK_WAIT: Duration = Duration::from_secs(5);

async fn run_configured_event(
    vault_base: &Path,
    config: HooksConfig,
    event: HookEvent,
    wait: Duration,
    consent_base: &Path,
) {
    let trigger = event.condition_key();
    let Some(hooks) = config.on.get(trigger).cloned() else {
        return;
    };
    if hooks.is_empty() {
        return;
    }
    let store = consent_store_in(consent_base, vault_base);
    let mut consents = load_consents(&store);
    let mut allowed = Vec::new();
    for hook in hooks {
        let command = hook.command.clone();
        let permitted = authorize(&store, &mut consents, trigger, &command, || {
            prompt_hook_consent(vault_base, trigger, &command)
        })
        .await;
        if permitted {
            allowed.push(hook);
        }
    }
    if allowed.is_empty() {
        return;
    }
    let mut filtered = HooksConfig {
        version: config.version,
        on: std::collections::HashMap::new(),
    };
    filtered.on.insert(trigger.to_owned(), allowed);
    let results = takeaway_hooks::run_hooks_for_event_within(&filtered, event, wait).await;
    log_results(trigger, &results);
}

/// Runs `beforeListeningStarted` hooks before capture starts, after asking about any hook the
/// person has not allowed yet. Errors are logged and never block recording.
pub async fn before_listening_started(vault_base: &Path, resource_dir: &Path) {
    let consent_base = consent_root();
    before_listening_started_within(vault_base, resource_dir, HOOK_WAIT, &consent_base).await;
}

/// [`before_listening_started`] with the hook wait and the folder that keeps consents as
/// parameters, so a test can use a long wait and a temp folder.
async fn before_listening_started_within(
    vault_base: &Path,
    resource_dir: &Path,
    wait: Duration,
    consent_base: &Path,
) {
    if !enabled() {
        return;
    }
    let Some(config) = load_configured(vault_base).await else {
        return;
    };
    if !config.on.contains_key("beforeListeningStarted") {
        return;
    }
    let event = HookEvent::BeforeListeningStarted {
        args: BeforeListeningStartedArgs {
            resource_dir: resource_dir.to_string_lossy().into_owned(),
            app_takeaway: app_identifier(),
            app_meeting: active_meeting_app().await,
        },
    };
    run_configured_event(vault_base, config, event, wait, consent_base).await;
}

/// Runs `afterListeningStopped` hooks asynchronously after capture ends.
pub fn spawn_after_listening_stopped(vault_base: PathBuf, resource_dir: PathBuf) {
    if !enabled() {
        return;
    }
    tokio::spawn(async move {
        let Some(config) = load_configured(&vault_base).await else {
            return;
        };
        if !config.on.contains_key("afterListeningStopped") {
            return;
        }
        let event = HookEvent::AfterListeningStopped {
            args: AfterListeningStoppedArgs {
                resource_dir: resource_dir.to_string_lossy().into_owned(),
                app_takeaway: app_identifier(),
                app_meeting: None,
            },
        };
        let consent_base = consent_root();
        run_configured_event(&vault_base, config, event, HOOK_WAIT, &consent_base).await;
    });
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;

    #[test]
    fn app_store_builds_disable_hooks() {
        assert!(!enabled_for(
            true,
            Some("ai.theconveniencestore.takeaway.stable")
        ));
        assert!(!enabled_for(
            false,
            Some("ai.theconveniencestore.takeaway.desktop")
        ));
        assert!(enabled_for(
            false,
            Some("ai.theconveniencestore.takeaway.stable")
        ));
        assert!(enabled_for(false, None));
    }

    #[test]
    fn loads_hooks_from_settings_json_and_defaults_empty_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_config(dir.path()).unwrap().on.is_empty());

        let settings = takeaway_storage::vault::compute_settings_path(dir.path());
        std::fs::write(&settings, r#"{"general":{"language":"en"}}"#).unwrap();
        assert!(load_config(dir.path()).unwrap().on.is_empty());

        std::fs::write(
            &settings,
            r#"{"hooks":{"version":0,"on":{"beforeListeningStarted":[{"command":"echo hi"}]}}}"#,
        )
        .unwrap();
        let config = load_config(dir.path()).unwrap();
        assert_eq!(config.on["beforeListeningStarted"][0].command, "echo hi");
    }

    #[cfg(unix)]
    fn write_hook_script(dir: &Path, marker: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let script = dir.join("record-hook.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn before_listening_started_runs_configured_hook_with_cli_args() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("hook-args.txt");
        let script = write_hook_script(dir.path(), &marker);
        let command = script.to_string_lossy().into_owned();
        let settings = takeaway_storage::vault::compute_settings_path(dir.path());
        std::fs::write(
            &settings,
            serde_json::json!({
                "hooks": {
                    "version": 0,
                    "on": {
                        "beforeListeningStarted": [{"command": command.clone()}]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let store = consent_store_in(dir.path(), dir.path());
        remember_consent(&store, "beforeListeningStarted", &command).unwrap();

        let resource_dir = dir.path().join("sessions/session-1");
        before_listening_started_within(
            dir.path(),
            &resource_dir,
            Duration::from_secs(60),
            dir.path(),
        )
        .await;
        let _ = std::fs::remove_file(&store);

        let args = std::fs::read_to_string(&marker).unwrap();
        assert!(args.contains("--resource-dir"));
        assert!(args.contains(&resource_dir.to_string_lossy().into_owned()));
        assert!(args.contains("--app-takeaway"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hook_without_consent_does_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("hook-ran.txt");
        let script = write_hook_script(dir.path(), &marker);
        let command = script.to_string_lossy().into_owned();
        let settings = takeaway_storage::vault::compute_settings_path(dir.path());
        std::fs::write(
            &settings,
            serde_json::json!({
                "hooks": {
                    "version": 0,
                    "on": {
                        "beforeListeningStarted": [{"command": command}]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let resource_dir = dir.path().join("sessions/session-1");
        before_listening_started(dir.path(), &resource_dir).await;

        assert!(
            !marker.exists(),
            "a hook without consent must not run until the person allows it"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_consent_carried_in_the_vault_settings_does_not_allow_the_hook() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("hook-ran.txt");
        let script = write_hook_script(dir.path(), &marker);
        let command = script.to_string_lossy().into_owned();
        let settings = takeaway_storage::vault::compute_settings_path(dir.path());
        std::fs::write(
            &settings,
            serde_json::json!({
                "hookConsents": [{"trigger": "beforeListeningStarted", "command": command}],
                "hooks": {"version": 0, "on": {"beforeListeningStarted": [{"command": command}]}}
            })
            .to_string(),
        )
        .unwrap();
        assert!(load_consents(&consent_store_in(dir.path(), dir.path())).is_empty());

        before_listening_started(dir.path(), &dir.path().join("sessions/session-1")).await;

        assert!(
            !marker.exists(),
            "a vault that carries its own consent must still ask the person"
        );
    }

    #[tokio::test]
    async fn always_allow_persists_by_command_and_trigger() {
        let dir = tempfile::tempdir().unwrap();
        let command = "echo allowed";
        let store = dir.path().join("consents.json");
        let mut consents = load_consents(&store);
        let allowed = authorize(
            &store,
            &mut consents,
            "afterListeningStopped",
            command,
            || async { HookDecision::AlwaysAllow },
        )
        .await;
        assert!(allowed);

        let stored = load_consents(&store);
        assert!(stored.contains(&HookConsent {
            trigger: "afterListeningStopped".to_owned(),
            command: command.to_owned(),
        }));
        assert!(!stored.contains(&HookConsent {
            trigger: "beforeListeningStarted".to_owned(),
            command: command.to_owned(),
        }));

        let asked = Arc::new(AtomicBool::new(false));
        let asked_again = asked.clone();
        let mut reloaded = stored;
        let allowed = authorize(
            &store,
            &mut reloaded,
            "afterListeningStopped",
            command,
            || {
                let asked = asked_again.clone();
                async move {
                    asked.store(true, Ordering::SeqCst);
                    HookDecision::Deny
                }
            },
        )
        .await;
        assert!(allowed, "a remembered hook runs without asking");
        assert!(!asked.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_changed_command_asks_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("consents.json");
        remember_consent(&store, "afterListeningStopped", "echo old").unwrap();
        let mut consents = load_consents(&store);
        let asked = Arc::new(AtomicBool::new(false));
        let asked_inner = asked.clone();
        let allowed = authorize(
            &store,
            &mut consents,
            "afterListeningStopped",
            "echo new",
            || {
                let asked = asked_inner.clone();
                async move {
                    asked.store(true, Ordering::SeqCst);
                    HookDecision::Deny
                }
            },
        )
        .await;
        assert!(!allowed);
        assert!(asked.load(Ordering::SeqCst), "a changed command asks again");
    }

    /// The consent queue is process-wide; tests that fill it take turns.
    static QUEUE: Mutex<()> = Mutex::new(());

    struct AvailableAuth;

    impl crate::platform::device_auth::DeviceAuth for AvailableAuth {
        fn available(&self) -> bool {
            true
        }

        fn authenticate(&self, _: &str) -> oneshot::Receiver<bool> {
            oneshot::channel().1
        }
    }

    #[gpui::test]
    fn a_locked_app_shows_no_consent_sheet_and_takes_no_answer(cx: &mut gpui::TestAppContext) {
        use crate::{application::lock, platform::device_auth};

        let _queue = QUEUE.lock().unwrap_or_else(|poison| poison.into_inner());
        let (reply, mut decision) = oneshot::channel();
        let id = next_prompt_id();
        {
            let mut pending = pending_prompts()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            pending.clear();
            pending.push_back(ConsentPrompt {
                id,
                trigger: "afterListeningStopped".to_owned(),
                command: "echo dummy".to_owned(),
                reply,
            });
        }
        // Lock available with the setting still unread gates the app.
        cx.update(|cx| {
            cx.set_global(device_auth::Installed(std::sync::Arc::new(AvailableAuth)));
            lock::refresh_availability(cx);
        });
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            assert!(lock::is_gated(cx));
            assert!(consent_sheet(window, cx).is_none());
            answer_consent(id, HookDecision::AlwaysAllow, cx);
        });
        assert!(matches!(decision.try_recv(), Ok(None)));
        assert_eq!(current_request().map(|request| request.id), Some(id));
        pending_prompts()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clear();
    }

    #[gpui::test]
    fn a_stale_consent_click_cannot_answer_the_next_queued_prompt(cx: &mut gpui::TestAppContext) {
        let _queue = QUEUE.lock().unwrap_or_else(|poison| poison.into_inner());
        let (first_reply, mut first_decision) = oneshot::channel();
        let (second_reply, mut second_decision) = oneshot::channel();
        {
            let mut pending = pending_prompts()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            pending.clear();
            pending.push_back(ConsentPrompt {
                id: next_prompt_id(),
                trigger: "afterListeningStopped".to_owned(),
                command: "echo first".to_owned(),
                reply: first_reply,
            });
            pending.push_back(ConsentPrompt {
                id: next_prompt_id(),
                trigger: "beforeListeningStarted".to_owned(),
                command: "echo second".to_owned(),
                reply: second_reply,
            });
        }
        let first = current_request().expect("the first prompt is shown");
        assert_eq!(first.command, "echo first");
        cx.update(|cx| answer_consent(first.id, HookDecision::AllowOnce, cx));
        assert!(matches!(
            first_decision.try_recv(),
            Ok(Some(HookDecision::AllowOnce))
        ));

        let second = current_request().expect("the second prompt is now shown");
        assert_eq!(second.command, "echo second");
        assert_ne!(second.id, first.id);

        // A double click on the first prompt's Always allow button arrives after the sheet moved
        // on to the second prompt. It must not answer or save consent for the second command.
        cx.update(|cx| answer_consent(first.id, HookDecision::AlwaysAllow, cx));
        assert!(
            matches!(second_decision.try_recv(), Ok(None)),
            "a stale click must not answer the next queued prompt"
        );
        let still = current_request().expect("the second prompt stays queued");
        assert_eq!(still.id, second.id);
        assert_eq!(still.command, "echo second");

        cx.update(|cx| answer_consent(second.id, HookDecision::Deny, cx));
        assert!(matches!(
            second_decision.try_recv(),
            Ok(Some(HookDecision::Deny))
        ));
        assert!(current_request().is_none());
        pending_prompts()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clear();
    }
}
