use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

use desktop_runtime::{CancellationToken, RuntimeHandle, ServiceError};
use futures::future::{Either, select};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, Focusable, KeyDownEvent, Render, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use serde_json::Value;

use crate::ui::{
    input::{InputEvent, TextInput},
    theme::{Theme, theme},
};

use super::{
    controls,
    settings::{self, Snapshot},
};
use crate::ui::a11y::Accessible;

const GENERAL_SETTINGS_KEYS: &[&str] = &[
    "autostart",
    "automatic_updates",
    "auto_join_scheduled_meetings",
    "auto_start_scheduled_meetings",
    "auto_stop_meetings",
    "floating_bar_enabled",
    "show_app_in_dock",
    "show_tray_icon",
    "notification_detect",
    "consent_auto_send_chat",
    "capture_meeting_chat",
    "capture_shared_screens",
];

type OnSelect = Rc<dyn Fn(&mut PreferencesView, String, &mut Context<PreferencesView>)>;

pub struct SelectOption {
    pub value: SharedString,
    pub label: SharedString,
    pub detail: Option<SharedString>,
    pub locale: &'static str,
}

impl SelectOption {
    pub fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            detail: None,
            locale: crate::i18n::SOURCE_LOCALE,
        }
    }

    pub fn localized(value: impl Into<SharedString>, label: crate::i18n::LocalizedText) -> Self {
        Self {
            value: value.into(),
            label: label.text.into(),
            detail: None,
            locale: label.locale,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShortcutCapture {
    Dictation,
    Recording,
}

/// The curated settings pages backed by `app_settings`.
/// Controls write immediately; writes to one key are
/// serialized so each compare-and-swap uses the revision the previous write produced.
pub struct PreferencesView {
    pub(super) runtime: RuntimeHandle,
    pub(super) storage_locations: Option<super::services::StorageLocations>,
    pub section: &'static str,
    snapshot: Option<Arc<Snapshot>>,
    desired: BTreeMap<String, Value>,
    saving: BTreeSet<String>,
    pub(super) menu: Option<&'static str>,
    pub(super) menu_search: Entity<TextInput>,
    pub(super) dictionary_input: Entity<TextInput>,
    pub(super) spoken_input: Entity<TextInput>,
    pub(super) spoken_index: Option<usize>,
    cancellation: CancellationToken,
    status: Option<String>,
    active: bool,
    pub(super) lock_available: bool,
    pub(super) authenticating: bool,
    pub(super) microphones: Vec<String>,
    pub(super) shortcut_capture: Option<ShortcutCapture>,
    pub(super) dictation_shortcut_error: Option<String>,
    pub(super) recording_shortcut_error: Option<String>,
    pub(super) dictation_shortcut_focus: gpui::FocusHandle,
    pub(super) recording_shortcut_focus: gpui::FocusHandle,
    pub(super) dictation_try: Entity<TextInput>,
    /// The transcript last copied from "Last dictation", for its Copied label.
    pub(super) dictation_copied: Option<SharedString>,
    /// "Report a problem" on the Privacy page: the person's words, and whether the last send
    /// went out.
    pub(super) problem_note: Entity<TextInput>,
    pub(super) problem_sent: Option<bool>,
    pub(super) ticket: super::ticket::Ticket,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ServiceError> for PreferencesView {}
impl EventEmitter<super::OpenSettingsPage> for PreferencesView {}

impl PreferencesView {
    pub fn new(
        runtime: RuntimeHandle,
        storage_locations: Option<super::services::StorageLocations>,
        cx: &mut Context<Self>,
    ) -> Self {
        let menu_search = cx.new(|cx| TextInput::new(crate::i18n::t("Search...", cx), cx).inline());
        let subscription = cx.subscribe(&menu_search, |_, _, _: &InputEvent, cx| cx.notify());
        let dictionary_input = cx.new(|cx| {
            TextInput::new(
                crate::i18n::t("Add names, jargon, or product terms to prefer", cx),
                cx,
            )
            .inline()
        });
        let dictionary_subscription =
            cx.subscribe(&dictionary_input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Submitted) {
                    this.add_dictionary_terms(cx);
                }
            });
        let spoken_input = cx.new(|cx| TextInput::new("", cx).inline());
        let spoken_subscription = cx.subscribe(&spoken_input, |this, _, event, cx| match event {
            InputEvent::Submitted => this.add_spoken_language(cx),
            _ => {
                this.spoken_index = None;
                cx.notify();
            }
        });
        let dictation_try = cx.new(|cx| {
            TextInput::new(
                crate::i18n::t("Click here, then use your dictation shortcut.", cx),
                cx,
            )
            .inline()
            .multiline()
            .rows(2, None)
        });
        let problem_note = cx.new(|cx| {
            TextInput::new(crate::i18n::t("What happened?", cx), cx)
                .multiline()
                .rows(3, Some(6))
        });
        let problem_subscription = cx.subscribe(&problem_note, |this, _, _: &InputEvent, cx| {
            this.problem_sent = None;
            cx.notify();
        });
        let (ticket, ticket_subscription) = super::ticket::Ticket::new(cx);
        let locale_subscription = cx.observe_global::<crate::i18n::LocaleState>(|this, cx| {
            let search_placeholder = crate::i18n::t("Search...", cx);
            this.menu_search
                .update(cx, |input, _| input.set_placeholder(search_placeholder));
            let dictionary_placeholder =
                crate::i18n::t("Add names, jargon, or product terms to prefer", cx);
            this.dictionary_input
                .update(cx, |input, _| input.set_placeholder(dictionary_placeholder));
            let dictation_placeholder =
                crate::i18n::t("Click here, then use your dictation shortcut.", cx);
            this.dictation_try
                .update(cx, |input, _| input.set_placeholder(dictation_placeholder));
            let problem_placeholder = crate::i18n::t("What happened?", cx);
            this.problem_note
                .update(cx, |input, _| input.set_placeholder(problem_placeholder));
            this.ticket.refresh_locale(cx);
            cx.notify();
        });
        let mut subscriptions = vec![
            subscription,
            dictionary_subscription,
            spoken_subscription,
            ticket_subscription,
            locale_subscription,
            problem_subscription,
        ];
        if let Some(status) = crate::dictation::DictationStatus::global(cx) {
            subscriptions.push(cx.observe(&status, |_, _, cx| cx.notify()));
        }
        if let Some(status) = crate::recording_shortcut::RecordingShortcutStatus::global(cx) {
            subscriptions.push(cx.observe(&status, |_, _, cx| cx.notify()));
        }
        // Leaving settings while listening for a shortcut must not leave global shortcuts paused.
        cx.on_release(|this: &mut Self, cx| {
            if this.shortcut_capture.is_some() {
                this.set_shortcut_capture(None, cx);
            }
        })
        .detach();
        let mut this = Self {
            runtime,
            storage_locations,
            section: "app",
            snapshot: None,
            desired: BTreeMap::new(),
            saving: BTreeSet::new(),
            menu: None,
            menu_search,
            dictionary_input,
            spoken_input,
            spoken_index: None,
            cancellation: CancellationToken::new(),
            status: None,
            active: true,
            lock_available: false,
            authenticating: false,
            microphones: Vec::new(),
            shortcut_capture: None,
            dictation_shortcut_error: None,
            recording_shortcut_error: None,
            dictation_shortcut_focus: cx.focus_handle(),
            recording_shortcut_focus: cx.focus_handle(),
            dictation_try,
            dictation_copied: None,
            problem_note,
            problem_sent: None,
            ticket,
            _subscriptions: subscriptions,
        };
        this.watch(cx);
        this
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        self.cancellation.cancel();
        self.cancellation = CancellationToken::new();
        let cancel = self.cancellation.clone();
        let reply = settings::watch(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let mut watch = match result {
                Ok(watch) => watch,
                Err(error) => {
                    if !cancel.is_cancelled() {
                        let _ = this.update(cx, |this, cx| this.fail(error, cx));
                    }
                    return;
                }
            };
            loop {
                if cancel.is_cancelled() {
                    break;
                }
                let error = watch
                    .terminal_error()
                    .or_else(|| watch.errors.try_recv().ok());
                if let Some(error) = error {
                    let _ = this.update(cx, |this, cx| this.fail(error, cx));
                    break;
                }
                let rows = watch.snapshots.borrow_and_update().rows.clone();
                let decoded = cx
                    .background_executor()
                    .spawn(async move { settings::decode(&rows).map(Arc::new) })
                    .await;
                if cancel.is_cancelled() {
                    break;
                }
                if this
                    .update(cx, |this, cx| match decoded {
                        Ok(snapshot) => {
                            this.status = None;
                            this.snapshot = Some(snapshot);
                            cx.notify();
                        }
                        Err(error) => this.fail(error, cx),
                    })
                    .is_err()
                {
                    break;
                }
                match select(
                    Box::pin(cancel.cancelled()),
                    Box::pin(watch.snapshots.changed()),
                )
                .await
                {
                    Either::Left(_) | Either::Right((Err(_), _)) => break,
                    Either::Right((Ok(()), _)) => {}
                }
            }
            let _ = watch.unsubscribe().await;
        })
        .detach();
    }

    fn fail(&mut self, error: ServiceError, cx: &mut Context<Self>) {
        self.status = Some(error.to_string());
        cx.emit(error);
        cx.notify();
    }

    pub fn loaded(&self) -> bool {
        self.snapshot.is_some()
    }

    /// The value shown for `key`: an unconfirmed write, else the stored or default value.
    pub fn value(&self, key: &str) -> Value {
        self.desired
            .get(key)
            .cloned()
            .or_else(|| {
                self.snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.get(key))
                    .map(|setting| setting.value.clone())
            })
            .or_else(|| {
                settings::definition(key)
                    .ok()
                    .map(|def| def.default.clone())
            })
            .unwrap_or(Value::Null)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.value(key) == Value::Bool(true)
    }

    pub fn text(&self, key: &str) -> String {
        self.value(key).as_str().unwrap_or_default().to_owned()
    }

    pub fn writable(&self, key: &str) -> bool {
        settings::write_gate(key).is_none()
            && self.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .get(key)
                    .is_none_or(|setting| setting.source != "Managed")
            })
    }

    pub fn set(&mut self, key: &str, value: Value, cx: &mut Context<Self>) {
        if let Some(reason) = settings::write_gate(key) {
            self.fail(ServiceError::Unsupported(reason.into()), cx);
            return;
        }
        self.desired.insert(key.to_owned(), value);
        self.flush(key.to_owned(), cx);
        cx.notify();
    }

    fn flush(&mut self, key: String, cx: &mut Context<Self>) {
        if self.saving.contains(&key) {
            return;
        }
        let (Some(value), Some(base)) = (
            self.desired.get(&key).cloned(),
            self.snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.get(&key))
                .cloned(),
        ) else {
            return;
        };
        if base.value == value {
            self.desired.remove(&key);
            return;
        }
        let previous_value = base.value.clone();
        let reply = settings::save(&self.runtime, key.clone(), base, value.clone());
        self.saving.insert(key.clone());
        cx.spawn(async move |this, cx| {
            let result = match reply {
                Ok(reply) => reply.receive().await,
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                this.saving.remove(&key);
                match result {
                    Ok(setting) => {
                        if let Err(error) =
                            crate::platform::system_settings::apply(&key, &setting.value, cx)
                        {
                            this.fail(error, cx);
                        }
                        if key == "personalization_dictionary_terms" {
                            let before = super::pages::stored_terms(
                                previous_value.as_str().unwrap_or_default(),
                            );
                            let after = super::pages::stored_terms(
                                setting.value.as_str().unwrap_or_default(),
                            );
                            if after.len() > before.len() {
                                crate::telemetry::track(
                                    "dictionary_updated",
                                    &[
                                        ("operation", serde_json::json!("added")),
                                        ("term_count", serde_json::json!(after.len())),
                                        (
                                            "added_count",
                                            serde_json::json!(after.len() - before.len()),
                                        ),
                                    ],
                                );
                            } else if after.len() < before.len() {
                                crate::telemetry::track(
                                    "dictionary_updated",
                                    &[
                                        ("operation", serde_json::json!("removed")),
                                        ("term_count", serde_json::json!(after.len())),
                                        (
                                            "removed_count",
                                            serde_json::json!(before.len() - after.len()),
                                        ),
                                    ],
                                );
                            } else if after != before {
                                crate::telemetry::track(
                                    "dictionary_updated",
                                    &[
                                        ("operation", serde_json::json!("edited")),
                                        ("term_count", serde_json::json!(after.len())),
                                        ("edited_count", serde_json::json!(1)),
                                    ],
                                );
                            }
                        }
                        if let Some(snapshot) = &mut this.snapshot {
                            Arc::make_mut(snapshot).insert(key.clone(), setting);
                        }
                        if let Some(snapshot) = &this.snapshot {
                            crate::telemetry::sync_settings_properties(snapshot);
                            if GENERAL_SETTINGS_KEYS.contains(&key.as_str()) {
                                let props: Vec<(&str, Value)> = GENERAL_SETTINGS_KEYS
                                    .iter()
                                    .map(|setting_key| {
                                        let enabled = snapshot
                                            .get(*setting_key)
                                            .map(|entry| entry.value == Value::Bool(true))
                                            .unwrap_or_else(|| {
                                                settings::definition(setting_key).ok().is_some_and(
                                                    |def| def.default == Value::Bool(true),
                                                )
                                            });
                                        (*setting_key, serde_json::json!(enabled))
                                    })
                                    .collect();
                                crate::telemetry::track("settings_changed", &props);
                            }
                        }
                        if key == "theme" {
                            this.apply_dock_icon(cx);
                        }
                        if this.desired.get(&key) == Some(&value) {
                            this.desired.remove(&key);
                        } else {
                            this.flush(key, cx);
                        }
                    }
                    Err(error) => {
                        this.desired.remove(&key);
                        if key == "ai_language" {
                            crate::i18n::set_locale(&this.text("ai_language"), cx);
                        }
                        this.fail(error, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn select(&mut self, section: &'static str, cx: &mut Context<Self>) {
        if !self.active {
            self.active = true;
            self.watch(cx);
        }
        if self.section != section {
            self.menu = None;
            self.set_shortcut_capture(None, cx);
        }
        if section == "privacy" {
            self.lock_available = crate::platform::device_auth::available(cx);
        }
        if section == "todo" {
            self.load_ticket(cx);
        }
        if matches!(section, "meetings" | "dictation") && self.section != section {
            self.load_microphones(cx);
        }
        self.section = section;
        cx.notify();
    }

    /// The Dock icon follows the app's appearance.
    fn apply_dock_icon(&mut self, cx: &mut Context<Self>) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let effect =
            crate::platform::system_settings::dock_icon(&self.text("theme"), settings::is_dark(cx));
        if let Err(error) = crate::platform::system_settings::apply_effect(effect, cx) {
            self.fail(error, cx);
        }
    }

    /// Lists the microphones, through the capture service when it is running.
    fn load_microphones(&mut self, cx: &mut Context<Self>) {
        let Some(request) = cx
            .try_global::<crate::meeting::MeetingServices>()
            .and_then(|services| services.capture.devices().ok())
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(devices)) = request.await {
                let _ = this.update(cx, |this, cx| {
                    this.microphones = devices.microphones;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Changing the app lock needs device authentication first.
    pub(super) fn toggle_lock(&mut self, next: bool, cx: &mut Context<Self>) {
        use crate::platform::device_auth;
        self.lock_available = crate::application::lock::refresh_availability(cx);
        if !self.lock_available || self.authenticating {
            cx.notify();
            return;
        }
        self.authenticating = true;
        let reply = device_auth::authenticate(device_auth::CHANGE_LOCK_SETTINGS, cx);
        cx.spawn(async move |this, cx| {
            let authenticated = reply.await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.authenticating = false;
                if authenticated {
                    this.set("lock_app", Value::Bool(next), cx);
                    // It locks as soon as the lock is turned on.
                    if next {
                        crate::application::lock::lock_app(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn suspend(&mut self, cx: &mut gpui::App) {
        self.active = false;
        self.menu = None;
        self.cancellation.cancel();
        self.set_shortcut_capture(None, cx);
    }

    pub fn cancel_shortcut_capture(&mut self, cx: &mut Context<Self>) {
        if self.shortcut_capture.is_some() {
            self.set_shortcut_capture(None, cx);
            cx.notify();
        }
    }

    /// Global dictation and recording shortcuts pause while any shortcut recorder listens for a
    /// new key combination.
    pub(super) fn set_shortcut_capture(
        &mut self,
        capture: Option<ShortcutCapture>,
        cx: &mut gpui::App,
    ) {
        self.shortcut_capture = capture;
        let capturing = capture.is_some();
        if let Some(status) = crate::dictation::DictationStatus::global(cx) {
            status.update(cx, |status, cx| {
                status.set_capturing_shortcut(capturing, cx)
            });
        }
        if let Some(status) = crate::recording_shortcut::RecordingShortcutStatus::global(cx) {
            status.update(cx, |status, cx| {
                status.set_capturing_shortcut(capturing, cx)
            });
        }
    }

    pub fn has_unsaved(&self, _: &gpui::App) -> bool {
        !self.desired.is_empty()
    }

    pub(super) fn switch_row(
        &self,
        key: &'static str,
        title: crate::i18n::LocalizedText,
        detail: Option<&'static str>,
        enabled: bool,
        colors: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let checked = self.flag(key);
        controls::setting_row(
            title.text,
            detail.map(Into::into),
            false,
            controls::switch(
                SharedString::from(format!("switch-{key}")),
                checked,
                enabled && self.writable(key),
                colors,
                cx.listener(move |this, _, _, cx| this.set(key, Value::Bool(!checked), cx)),
            )
            .aria_label(title.text),
            colors,
        )
        .a11y_language(title.locale)
        .into_any_element()
    }

    /// A select, searchable when `searchable` is set. Searchable menus are `width` wide;
    /// others fit their items and are at least as wide as the trigger.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dropdown_select(
        &self,
        id: &'static str,
        options: Vec<SelectOption>,
        selected: &str,
        placeholder: crate::i18n::LocalizedText,
        enabled: bool,
        searchable: bool,
        width: f32,
        on_select: impl Fn(&mut Self, String, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme(window);
        let selected_option = options
            .iter()
            .find(|option| option.value.as_ref() == selected);
        let trigger_locale = if placeholder.text.is_empty() {
            crate::i18n::SOURCE_LOCALE
        } else {
            placeholder.locale
        };
        let label = selected_option.map(|option| match &option.detail {
            Some(detail) if searchable => format!("{} ({detail})", option.label).into(),
            _ => option.label.clone(),
        });
        let open = self.menu == Some(id);
        let trigger = controls::select_trigger(id, label, placeholder.text, enabled, &colors)
            .aria_label(if placeholder.text.is_empty() {
                "Select"
            } else {
                placeholder.text
            })
            .aria_expanded(open)
            .when(enabled, |view| {
                view.on_click(cx.listener(move |this, _, _, cx| {
                    this.menu = Some(id);
                    if searchable {
                        let placeholder = crate::i18n::t("Search...", cx);
                        this.menu_search.update(cx, |search, cx| {
                            search.set_placeholder(placeholder);
                            search.set_text(String::new(), cx);
                        });
                    }
                    cx.notify();
                }))
            });
        let trigger = crate::i18n::locale_scope(
            SharedString::from(format!("locale:{id}-trigger")),
            trigger_locale,
            trigger,
        );
        let on_select: OnSelect = Rc::new(on_select);
        let query = self.menu_search.read(cx).buffer.text.to_lowercase();
        let menu = open.then(|| {
            let visible = options
                .into_iter()
                .filter(|option| {
                    !searchable
                        || query.trim().is_empty()
                        || format!(
                            "{} {}",
                            option.label,
                            option.detail.as_deref().unwrap_or_default()
                        )
                        .to_lowercase()
                        .contains(query.trim())
                })
                .collect::<Vec<_>>();
            let empty = visible.is_empty();
            controls::menu_panel(&colors)
                .when(searchable, |view| view.w(px(width)))
                .when(searchable, |view| {
                    view.child(
                        div()
                            .h(px(36.))
                            .px_2()
                            .mb_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .border_b_1()
                            .border_color(colors.border)
                            .text_sm()
                            .child(controls::icon(
                                "Search01Icon.svg",
                                16.,
                                colors.muted_foreground,
                            ))
                            .child(div().flex_1().h(px(20.)).child(self.menu_search.clone())),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-options")))
                        .max_h(px(250.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .when(empty, |view| {
                            let no_results = crate::i18n::t_resolved("No results found.", cx);
                            view.child(
                                div()
                                    .id("no-results")
                                    .a11y_text(no_results.text)
                                    .a11y_language(no_results.locale)
                                    .px_2()
                                    .py(px(6.))
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .child(no_results.text),
                            )
                        })
                        .children(visible.into_iter().map(|option| {
                            let value = option.value.to_string();
                            let locale = option.locale;
                            let on_select = on_select.clone();
                            let item_id = SharedString::from(format!("{id}-{value}"));
                            let locale_id = SharedString::from(format!("locale:{id}-{value}"));
                            let item = if searchable {
                                controls::command_item(
                                    item_id,
                                    option.label,
                                    option.detail,
                                    value == selected,
                                    &colors,
                                )
                            } else {
                                controls::menu_item(
                                    item_id,
                                    option.label,
                                    option.detail,
                                    value == selected,
                                    &colors,
                                )
                            };
                            let item = item.on_click(cx.listener(move |this, _, _, cx| {
                                this.menu = None;
                                on_select(this, value.clone(), cx);
                                cx.notify();
                            }));
                            crate::i18n::locale_scope(locale_id, locale, item)
                        })),
                )
        });
        div()
            .relative()
            .w_full()
            .child(trigger)
            .child(controls::dropdown_focusing(
                SharedString::from(format!("{id}-menu")),
                menu,
                width > controls::CONTROL_WIDTH,
                searchable.then(|| self.menu_search.read(cx).focus_handle(cx)),
                |this: &mut Self| this.menu = None,
                window,
                cx,
            ))
            .into_any_element()
    }
}

impl Drop for PreferencesView {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl Render for PreferencesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme(window);
        let page = match self.section {
            "app" => self.general(window, cx),
            "appearance" => self.appearance(window, cx),
            "notifications" => self.notifications(window, cx),
            "meetings" => div()
                .flex()
                .flex_col()
                .gap(px(32.))
                .child(self.meetings(window, cx))
                .into_any_element(),
            "privacy" => self.privacy(window, cx),
            "dictation" => self.dictation(window, cx),
            "dictionary" => self.dictionary(window, cx),
            "todo" => self.ticket(window, cx),
            _ => div().into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.menu.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .when_some(self.status.clone(), |view, status| {
                view.child(div().text_sm().text_color(colors.destructive).child(status))
            })
            .child(page)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use desktop_runtime::Profile;
    use gpui::{AppContext, TestAppContext};

    use super::*;

    /// Runs foreground work until `done`, letting replies from the runtime's threads land.
    fn settle(cx: &mut TestAppContext, done: impl Fn(&mut TestAppContext) -> bool) {
        for _ in 0..400 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("settings view did not settle");
    }

    #[gpui::test]
    fn rapid_changes_to_one_setting_persist_the_last_value(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let view = cx.new(|cx| PreferencesView::new(runtime.clone(), None, cx));
        settle(cx, |cx| view.read_with(cx, |view, _| view.loaded()));

        view.update(cx, |view, cx| {
            for value in [true, false, true] {
                view.set("use_24_hour_time", Value::Bool(value), cx);
            }
            assert!(view.flag("use_24_hour_time"));
        });
        settle(cx, |cx| {
            view.read_with(cx, |view, cx| !view.has_unsaved(cx))
        });

        view.read_with(cx, |view, _| assert_eq!(view.status, None));
        let stored = futures::executor::block_on(async {
            let watch = settings::watch(&runtime).unwrap().receive().await.unwrap();
            let snapshot = settings::decode(&watch.snapshots.borrow().rows).unwrap();
            watch.unsubscribe().await.unwrap();
            snapshot
        });
        assert_eq!(stored["use_24_hour_time"].value, Value::Bool(true));
        assert_eq!(stored["use_24_hour_time"].source, "Device");
        drop(view);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[gpui::test]
    fn leaving_settings_while_recording_a_shortcut_resumes_global_shortcuts(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let dictation_status = cx.update(crate::dictation::DictationStatus::install);
        let recording_status =
            cx.update(crate::recording_shortcut::RecordingShortcutStatus::install);
        let view = cx.new(|cx| PreferencesView::new(runtime.clone(), None, cx));
        view.update(cx, |view, cx| {
            view.set_shortcut_capture(Some(ShortcutCapture::Recording), cx)
        });
        assert!(dictation_status.read_with(cx, |status, _| status.capturing_shortcut));
        assert!(recording_status.read_with(cx, |status, _| status.capturing_shortcut));
        // Dropped entities are released when the app next flushes its effects.
        cx.update(|_| drop(view));
        assert!(!dictation_status.read_with(cx, |status, _| status.capturing_shortcut));
        assert!(!recording_status.read_with(cx, |status, _| status.capturing_shortcut));
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    #[gpui::test]
    fn recording_shortcut_settings_validate_rebind_and_clear_persisted_value(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let view = cx.new(|cx| PreferencesView::new(runtime.clone(), None, cx));
        settle(cx, |cx| view.read_with(cx, |view, _| view.loaded()));

        view.read_with(cx, |view, _| {
            assert_eq!(view.text("recording_shortcut"), "")
        });

        // The settings watch re-reads after each write, so a snapshot read just before a save
        // can land after it confirms: wait for the shown value, not only for the save.
        let shows = |cx: &mut TestAppContext, key: &'static str, expected: &'static str| {
            settle(cx, |cx| {
                view.read_with(cx, |view, cx| {
                    !view.has_unsaved(cx) && view.text(key) == expected
                })
            })
        };

        // Rebind to a valid shortcut and persist.
        view.update(cx, |view, cx| {
            view.save_recording_shortcut("Control+Alt+KeyR".into(), cx)
        });
        shows(cx, "recording_shortcut", "Control+Alt+KeyR");
        view.read_with(cx, |view, _| {
            assert_eq!(view.recording_shortcut_error, None);
        });

        // Unmodified key is rejected without overwriting the saved shortcut.
        view.update(cx, |view, cx| {
            view.save_recording_shortcut("KeyR".into(), cx)
        });
        shows(cx, "recording_shortcut", "Control+Alt+KeyR");
        view.read_with(cx, |view, _| {
            assert!(view.recording_shortcut_error.is_some());
        });

        // Clearing resets to empty and clears the inline error.
        view.update(cx, |view, cx| view.clear_recording_shortcut(cx));
        shows(cx, "recording_shortcut", "");
        view.read_with(cx, |view, _| {
            assert_eq!(view.recording_shortcut_error, None);
        });

        // A dictation shortcut kept while dictation is off does not block choosing the same key.
        // With dictation on, and no account at all, the conflict is rejected.
        view.update(cx, |view, cx| {
            view.set("dictation_enabled", Value::Bool(false), cx);
            view.set(
                "dictation_shortcut",
                Value::String("Control+Alt+Space".into()),
                cx,
            );
        });
        shows(cx, "dictation_shortcut", "Control+Alt+Space");
        settle(cx, |cx| {
            view.read_with(cx, |view, _| !view.flag("dictation_enabled"))
        });
        view.update(cx, |view, cx| {
            view.save_recording_shortcut("Control+Alt+Space".into(), cx)
        });
        shows(cx, "recording_shortcut", "Control+Alt+Space");
        view.read_with(cx, |view, _| {
            assert_eq!(view.recording_shortcut_error, None);
        });

        view.update(cx, |view, cx| {
            view.save_recording_shortcut("Control+Alt+KeyR".into(), cx)
        });
        shows(cx, "recording_shortcut", "Control+Alt+KeyR");
        view.update(cx, |view, cx| {
            view.set("dictation_enabled", Value::Bool(true), cx)
        });
        settle(cx, |cx| {
            view.read_with(cx, |view, _| view.flag("dictation_enabled"))
        });
        view.update(cx, |view, cx| {
            view.save_recording_shortcut("Control+Alt+Space".into(), cx)
        });
        shows(cx, "recording_shortcut", "Control+Alt+KeyR");
        view.read_with(cx, |view, _| {
            assert!(view.recording_shortcut_error.is_some());
        });

        drop(view);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }

    struct FakeAuth(bool);

    impl crate::platform::device_auth::DeviceAuth for FakeAuth {
        fn available(&self) -> bool {
            true
        }

        fn authenticate(&self, _: &str) -> futures::channel::oneshot::Receiver<bool> {
            let (sender, receiver) = futures::channel::oneshot::channel();
            let _ = sender.send(self.0);
            receiver
        }
    }

    #[gpui::test]
    fn app_lock_changes_only_after_device_authentication(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(ready.receive()).unwrap();
        let view = cx.new(|cx| PreferencesView::new(runtime.clone(), None, cx));
        settle(cx, |cx| view.read_with(cx, |view, _| view.loaded()));

        for (approved, expected) in [(false, false), (true, true)] {
            cx.update(|cx| {
                cx.set_global(crate::platform::device_auth::Installed(Arc::new(FakeAuth(
                    approved,
                ))))
            });
            view.update(cx, |view, cx| view.toggle_lock(true, cx));
            settle(cx, |cx| {
                view.read_with(cx, |view, cx| !view.authenticating && !view.has_unsaved(cx))
            });
            view.read_with(cx, |view, _| assert_eq!(view.flag("lock_app"), expected));
        }
        drop(view);
        futures::executor::block_on(runtime.shutdown()).unwrap();
    }
}
