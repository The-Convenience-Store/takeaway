use std::{collections::BTreeMap, sync::OnceLock};

use desktop_runtime::{QueryWatch, Reply, Result, RuntimeHandle, ServiceError};
use serde_json::{Value, json};

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;

pub const MAX_VALUE_BYTES: usize = 512 * 1024;

#[derive(Debug)]
pub struct Definition {
    pub key: String,
    pub kind: String,
    pub default: Value,
}

pub fn definitions() -> &'static [Definition] {
    static DEFINITIONS: OnceLock<Vec<Definition>> = OnceLock::new();
    DEFINITIONS.get_or_init(|| {
        let value: Value =
            serde_json::from_str(include_str!("settings-schema.json")).expect("settings schema");
        value
            .as_object()
            .expect("schema object")
            .iter()
            .map(|(key, value)| Definition {
                key: key.clone(),
                kind: value["type"].as_str().expect("type").into(),
                default: value["default"].clone(),
            })
            .collect()
    })
}

pub fn definition(key: &str) -> Result<&'static Definition> {
    definitions()
        .iter()
        .find(|definition| definition.key == key)
        .ok_or_else(|| ServiceError::Unsupported("Unknown preference".into()))
}

pub fn write_gate(key: &str) -> Option<&'static str> {
    match key {
        "current_stt_provider" | "current_stt_model" | "local_stt_model_path" => {
            Some("Requires model inspection and successful engine startup before persistence.")
        }
        "current_llm_provider" | "current_llm_model" => {
            Some("Requires provider validation before persistence.")
        }
        _ => None,
    }
}

/// Applies the `theme` preference to every window: "light", "dark", or "system".
pub fn apply_theme(theme: &str, cx: &mut gpui::App) {
    cx.set_window_appearance(match theme {
        "light" => Some(gpui::WindowAppearance::Light),
        "dark" => Some(gpui::WindowAppearance::Dark),
        _ => None,
    });
}

pub fn is_dark(cx: &gpui::App) -> bool {
    matches!(
        cx.window_appearance(),
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
    )
}

/// Applies the saved theme and the native side effects of stored settings once the library
/// is readable.
pub fn apply_stored_preferences(runtime: &RuntimeHandle, cx: &mut gpui::App) {
    let runtime = runtime.clone();
    cx.spawn(async move |cx| {
        let mut state = runtime.state();
        loop {
            match &*state.borrow() {
                desktop_runtime::RuntimeState::Ready => break,
                desktop_runtime::RuntimeState::Starting => {}
                desktop_runtime::RuntimeState::Draining
                | desktop_runtime::RuntimeState::Flushing
                | desktop_runtime::RuntimeState::Delayed(_)
                | desktop_runtime::RuntimeState::Closed(_) => return,
            }
            if state.changed().await.is_err() {
                return;
            }
        }
        let Ok(reply) = watch(&runtime) else {
            return;
        };
        let Ok(watch) = reply.receive().await else {
            return;
        };
        let snapshot = decode(&watch.snapshots.borrow().rows).ok();
        if let Some(snapshot) = snapshot.as_ref() {
            let language = snapshot
                .get("ai_language")
                .and_then(|setting| setting.value.as_str())
                .unwrap_or_default()
                .to_owned();
            cx.update(|cx| {
                crate::i18n::set_locale(&language, cx);
            });
        }
        let _ = watch.unsubscribe().await;
        let Some(snapshot) = snapshot else {
            return;
        };
        cx.update(|cx| {
            let text = |key: &str| {
                snapshot
                    .get(key)
                    .and_then(|setting| setting.value.as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            apply_theme(&text("theme"), cx);
            if cfg!(target_os = "macos") {
                let icon = crate::platform::system_settings::dock_icon(&text("theme"), is_dark(cx));
                if let Err(error) = crate::platform::system_settings::apply_effect(icon, cx) {
                    tracing::warn!(%error, "stored app icon could not be applied");
                }
            }
            for key in crate::platform::system_settings::KEYS {
                if let Some(setting) = snapshot.get(key)
                    && let Err(error) =
                        crate::platform::system_settings::apply(key, &setting.value, cx)
                {
                    tracing::warn!(key, %error, "stored setting side effect failed");
                }
            }
        });
    })
    .detach();
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Revision {
    local: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    pub value: Value,
    pub revision: Revision,
    pub source: &'static str,
}

pub type Snapshot = BTreeMap<String, Setting>;

fn raw<'a>(rows: &'a [Value], key: &str, rank: u64) -> Option<&'a str> {
    rows.iter()
        .find(|row| row["id"] == key && row["source_rank"] == rank)?
        .get("value_json")?
        .as_str()
}

fn parse(value: Option<&str>) -> Option<Value> {
    value.and_then(|value| serde_json::from_str(value).ok())
}

fn retention(value: &Value) -> Option<Value> {
    match value {
        Value::String(value)
            if [
                "none",
                "oneDay",
                "threeDays",
                "oneWeek",
                "oneMonth",
                "forever",
            ]
            .contains(&value.as_str()) =>
        {
            Some(json!(value))
        }
        _ => None,
    }
}

pub fn normalize(def: &Definition, value: Value) -> Option<Value> {
    if def.key == "audio_retention" {
        return retention(&value);
    }
    if [
        "spoken_languages",
        "personalization_dictionary_terms",
        "ignored_platforms",
        "included_platforms",
    ]
    .contains(&def.key.as_str())
    {
        if value.is_array() {
            return Some(json!(value.to_string()));
        }
        let text = value.as_str()?;
        if serde_json::from_str::<Value>(text).is_ok_and(|value| value.is_array()) {
            return Some(value);
        }
        return None;
    }
    match def.kind.as_str() {
        "boolean" if value.is_boolean() => Some(value),
        "number" if value.is_number() => Some(value),
        "string" if value.is_string() => Some(value),
        _ => None,
    }
}

pub fn decode(rows: &[Value]) -> Result<Snapshot> {
    if rows.iter().any(|row| row["oversized"] == 1) {
        return Err(ServiceError::Unsupported(
            "A stored preference exceeds the 512 KiB read limit; it has not been changed.".into(),
        ));
    }
    let mut snapshot = Snapshot::new();
    for def in definitions() {
        let local = raw(rows, &def.key, 0);
        let direct = parse(local).and_then(|value| normalize(def, value));
        let managed = rows
            .iter()
            .any(|row| row["id"] == def.key.as_str() && row["source_rank"] == 1);
        let source = if managed {
            "Managed"
        } else if direct.is_some() {
            "Device"
        } else {
            "Default"
        };
        snapshot.insert(
            def.key.clone(),
            Setting {
                value: direct.unwrap_or_else(|| def.default.clone()),
                source,
                revision: Revision {
                    local: local.map(str::to_owned),
                },
            },
        );
    }
    Ok(snapshot)
}

pub fn watch(runtime: &RuntimeHandle) -> Result<Reply<QueryWatch>> {
    let keys: Vec<&str> = definitions().iter().map(|def| def.key.as_str()).collect();
    runtime.watch_query(
        format!(
            "SELECT id, CASE WHEN length(CAST(value_json AS BLOB)) <= {MAX_VALUE_BYTES} THEN value_json END AS value_json,
             length(CAST(value_json AS BLOB)) > {MAX_VALUE_BYTES} AS oversized, 0 AS source_rank
             FROM app_settings WHERE id IN (SELECT value FROM json_each(?1))
             UNION ALL
             SELECT id, NULL, 0, 1 FROM managed_app_settings WHERE id IN (SELECT value FROM json_each(?1))
             ORDER BY id, source_rank"
        ),
        vec![json!(json!(keys).to_string())],
    )
}

pub fn save(
    runtime: &RuntimeHandle,
    key: String,
    base: Setting,
    value: Value,
) -> Result<Reply<Setting>> {
    let def = definition(&key)?;
    if let Some(reason) = write_gate(&key) {
        return Err(ServiceError::Unsupported(reason.into()));
    }
    let value = normalize(def, value)
        .ok_or_else(|| ServiceError::Failed("Invalid preference value".into()))?;
    crate::telemetry::consent_saving(&key, &value);
    runtime.submit(move |services| async move {
        let serialized = value.to_string();
        if serialized.len() > MAX_VALUE_BYTES {
            return Err(ServiceError::Unsupported(
                "Preference exceeds 512 KiB".into(),
            ));
        }
        let rows = services
            .executor
            .execute(
                "INSERT INTO app_settings (id, value_json, updated_at)
             SELECT ?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE (SELECT value_json FROM app_settings WHERE id = ?1) IS ?3
             ON CONFLICT(id) DO UPDATE SET value_json = excluded.value_json,
                updated_at = excluded.updated_at
             RETURNING id"
                    .into(),
                vec![json!(key), json!(serialized), json!(base.revision.local)],
            )
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
        if rows.is_empty() {
            return Err(ServiceError::Conflict);
        }
        Ok(Setting {
            value,
            revision: Revision {
                local: Some(serialized),
            },
            source: "Device",
        })
    })
}

#[derive(Clone, Debug)]
pub struct Draft {
    pub base: Setting,
    pub latest: Setting,
    pub text: String,
    pub dirty: bool,
    pub saving: bool,
    pub error: Option<String>,
}

impl Draft {
    pub fn new(base: Setting) -> Self {
        Self {
            text: base
                .value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| base.value.to_string()),
            latest: base.clone(),
            base,
            dirty: false,
            saving: false,
            error: None,
        }
    }

    pub fn observe(&mut self, value: Setting) {
        self.latest = value.clone();
        if !self.dirty && !self.saving {
            *self = Self::new(value);
        }
    }

    pub fn restore(&mut self) {
        *self = Self::new(self.latest.clone());
    }

    pub fn saved(&mut self, value: Setting, submitted: &str) {
        if self.latest == self.base {
            self.latest = value.clone();
        }
        self.base = value;
        self.dirty = self.text != submitted;
        self.saving = false;
    }

    pub fn value(&self, def: &Definition) -> Result<Value> {
        let value = if def.kind == "string" {
            json!(self.text)
        } else {
            serde_json::from_str(&self.text)
                .map_err(|_| ServiceError::Failed(format!("Expected {}", def.kind).into()))?
        };
        normalize(def, value)
            .ok_or_else(|| ServiceError::Failed(format!("Expected {}", def.kind).into()))
    }
}
