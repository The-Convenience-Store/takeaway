//! Meeting imports: where exports come from,
//! installed-app detection, and provider-scoped imports recorded in
//! `migration_import_runs` so repeated syncs and files are recognized.

use std::{io::Read, path::PathBuf, sync::Arc};

use desktop_runtime::{CancellationToken, Result, RuntimeHandle};
use gpui::{App, Global};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use takeaway_db_execute::TransactionStatement;

use super::{data, failure};

const IMPORTER_VERSION: i64 = 2;
pub const EXTENSIONS: &[&str] = &["csv", "json", "md", "markdown", "srt", "txt", "vtt"];
pub const DOCUMENTATION_URL: &str = "https://github.com/The-Convenience-Store/takeaway";

#[derive(Debug, PartialEq, Eq)]
pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    native_names: &'static [&'static str],
    bundle_ids: &'static [&'static str],
    always: bool,
}

impl Provider {
    pub fn icon(&self) -> Option<&'static str> {
        match self.id {
            "google-meet" => Some("product/GoogleMeet.png"),
            _ => None,
        }
    }
}

const fn provider(
    id: &'static str,
    name: &'static str,
    native_names: &'static [&'static str],
    bundle_ids: &'static [&'static str],
) -> Provider {
    Provider {
        id,
        name,
        native_names,
        bundle_ids,
        always: false,
    }
}

/// Where meeting exports come from: the meeting platforms, found by their installed apps, and
/// any other app's export files, which are always offered.
pub const PROVIDERS: &[Provider] = &[
    Provider {
        always: true,
        ..provider("google-meet", "Google Meet", &["Google Meet"], &[])
    },
    provider(
        "zoom",
        "Zoom",
        &["zoom.us", "Zoom", "Zoom Workplace"],
        &["us.zoom.xos"],
    ),
    provider(
        "microsoft-teams",
        "Microsoft Teams",
        &["Microsoft Teams", "Microsoft Teams (work or school)"],
        &["com.microsoft.teams", "com.microsoft.teams2"],
    ),
    provider(
        "webex",
        "Webex",
        &["Webex", "Cisco Webex Meetings"],
        &["com.cisco.webex", "com.webex"],
    ),
    provider(
        "slack-huddles",
        "Slack Huddles",
        &["Slack"],
        &["com.tinyspeck.slackmacgap"],
    ),
    Provider {
        always: true,
        ..provider("other", "Another app", &[], &[])
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
}

pub trait InstalledApps: Send + Sync {
    fn list(&self) -> Result<Vec<InstalledApp>>;
}

/// Replaces the system app list (tests and screenshots).
#[derive(Clone)]
pub struct InstalledAppsOverride(pub Arc<dyn InstalledApps>);

impl Global for InstalledAppsOverride {}

pub fn installed_apps(cx: &App) -> Arc<dyn InstalledApps> {
    cx.try_global::<InstalledAppsOverride>()
        .map(|installed| installed.0.clone())
        .unwrap_or_else(|| Arc::new(SystemApps))
}

/// Application bundles in `/Applications` and `~/Applications`, named by their bundle
/// directory; bundle identifiers are not read.
pub struct SystemApps;

impl InstalledApps for SystemApps {
    fn list(&self) -> Result<Vec<InstalledApp>> {
        if !cfg!(target_os = "macos") {
            return Ok(Vec::new());
        }
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Applications"));
        }
        let mut apps = Vec::new();
        while let Some(directory) = roots.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                match path.extension().and_then(|value| value.to_str()) {
                    Some("app") => {
                        if let Some(name) = path.file_stem().and_then(|value| value.to_str()) {
                            apps.push(InstalledApp {
                                id: name.to_owned(),
                                name: name.to_owned(),
                            });
                        }
                    }
                    _ => roots.push(path),
                }
            }
        }
        Ok(apps)
    }
}

fn normalize(value: &str) -> String {
    let lower = value.trim().to_lowercase();
    let lower = lower.strip_suffix(".app").unwrap_or(&lower);
    lower
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The providers whose apps are installed, by name.
pub fn detect(installed: &[InstalledApp]) -> Vec<&'static Provider> {
    let installed = installed
        .iter()
        .map(|app| (app.id.to_lowercase(), normalize(&app.name)))
        .collect::<Vec<_>>();
    let mut providers = PROVIDERS
        .iter()
        .filter(|provider| {
            provider.always
                || installed.iter().any(|(id, name)| {
                    provider
                        .native_names
                        .iter()
                        .any(|native| *name == normalize(native))
                        || provider
                            .bundle_ids
                            .iter()
                            .any(|bundle| *id == bundle.to_lowercase())
                })
        })
        .collect::<Vec<_>>();
    // Alphabetical, with the catch-all for any other app last.
    providers.sort_by_key(|provider| (provider.id == "other", provider.name.to_lowercase()));
    providers
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportResult {
    pub discovered: i64,
    pub imported: i64,
    pub matched: i64,
    pub conflicts: i64,
    pub errors: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRun {
    pub provider_id: String,
    pub result: ImportResult,
}

#[derive(Clone, Debug)]
pub struct TextFile {
    pub path: String,
    pub content: String,
}

/// The latest runs, newest first.
pub async fn history(runtime: &RuntimeHandle) -> Result<Vec<ImportRun>> {
    let rows = runtime
        .read(CancellationToken::new(), |services| async move {
            services
                .executor
                .execute(
                    "SELECT source_root, imported_count, matched_count, conflict_count, error_count, discovered_count FROM migration_import_runs WHERE source_root LIKE 'meeting-import:%' ORDER BY started_at DESC LIMIT 20".into(),
                    vec![],
                )
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    Ok(rows
        .iter()
        .map(|row| ImportRun {
            provider_id: row["source_root"]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches("meeting-import:")
                .to_owned(),
            result: ImportResult {
                discovered: row["discovered_count"].as_i64().unwrap_or(0),
                imported: row["imported_count"].as_i64().unwrap_or(0),
                matched: row["matched_count"].as_i64().unwrap_or(0),
                conflicts: row["conflict_count"].as_i64().unwrap_or(0),
                errors: row["error_count"].as_i64().unwrap_or(0),
            },
        })
        .collect())
}

/// Reads export files with the same limits as the generic file import.
pub fn read_files(paths: Vec<PathBuf>) -> Result<Vec<TextFile>> {
    if paths.is_empty() || paths.len() > 1000 {
        return Err(failure("Select between 1 and 1,000 files"));
    }
    let mut total = 0;
    paths
        .into_iter()
        .map(|path| {
            let metadata = std::fs::metadata(&path).map_err(failure)?;
            total += metadata.len();
            if !metadata.is_file() || metadata.len() > 20 * 1024 * 1024 || total > 100 * 1024 * 1024
            {
                return Err(failure("Import exceeds 20 MB per file or 100 MB total"));
            }
            let mut content = String::new();
            std::fs::File::open(&path)
                .map_err(failure)?
                .take(20 * 1024 * 1024)
                .read_to_string(&mut content)
                .map_err(failure)?;
            Ok(TextFile {
                path: path.display().to_string(),
                content,
            })
        })
        .collect()
}

/// Each file once per content hash, each meeting once per stable ID. Meetings that already
/// exist count as needing review.
pub async fn run(
    runtime: &RuntimeHandle,
    provider: &str,
    files: Vec<TextFile>,
) -> Result<ImportResult> {
    let mut totals = ImportResult::default();
    if files.is_empty() {
        return Err(failure("Select at least one export file"));
    }
    let run_id = uuid::Uuid::new_v4().to_string();
    let source_kind = format!("meeting-export:{provider}");
    transaction(
        runtime,
        vec![data::statement(
            "INSERT INTO migration_import_runs (id, importer_version, source_root, dry_run, status) VALUES (?, ?, ?, 0, 'running')",
            vec![json!(run_id), json!(IMPORTER_VERSION), json!(format!("meeting-import:{provider}"))],
        )],
    )
    .await?;
    for (index, file) in files.into_iter().enumerate() {
        let item = format!("{run_id}:item:{index}");
        let sha = sha256(&file.content);
        if let Some(prior) = prior_import(runtime, &file.path, &source_kind, &sha).await? {
            totals.discovered += prior;
            totals.matched += prior;
            transaction(runtime, vec![data::statement(
                "INSERT INTO migration_import_items (id, run_id, source_path, source_kind, source_sha256, status, discovered_count, imported_count, matched_count, completed_at) VALUES (?, ?, ?, ?, ?, 'unchanged', ?, 0, ?, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                vec![json!(item), json!(run_id), json!(file.path), json!(source_kind), json!(sha), json!(prior), json!(prior)],
            )]).await?;
            continue;
        }
        match import_file(runtime, provider, &run_id, &item, &file, &sha, &source_kind).await {
            Ok(result) => {
                totals.discovered += result.discovered;
                totals.imported += result.imported;
                totals.matched += result.matched;
                totals.conflicts += result.conflicts;
            }
            Err(error) => {
                totals.discovered += 1;
                totals.errors += 1;
                transaction(runtime, vec![data::statement(
                    "INSERT INTO migration_import_items (id, run_id, source_path, source_kind, source_sha256, status, discovered_count, skipped_count, error, completed_at) VALUES (?, ?, ?, ?, ?, 'error', 1, 1, ?, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                    vec![json!(item), json!(run_id), json!(file.path), json!(source_kind), json!(sha), json!(error.to_string())],
                )]).await?;
            }
        }
    }
    let status = if totals.errors > 0 {
        "completed_with_issues"
    } else if totals.conflicts > 0 {
        "completed_with_conflicts"
    } else {
        "completed"
    };
    transaction(runtime, vec![data::statement(
        "UPDATE migration_import_runs SET status = ?, discovered_count = ?, imported_count = ?, matched_count = ?, skipped_count = ?, conflict_count = ?, error_count = ?, completed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?",
        vec![json!(status), json!(totals.discovered), json!(totals.imported), json!(totals.matched), json!(totals.errors), json!(totals.conflicts), json!(totals.errors), json!(run_id)],
    )]).await?;
    Ok(totals)
}

#[allow(clippy::too_many_arguments)]
async fn import_file(
    runtime: &RuntimeHandle,
    provider: &str,
    run_id: &str,
    item: &str,
    file: &TextFile,
    sha: &str,
    source_kind: &str,
) -> Result<ImportResult> {
    let path = std::path::Path::new(&file.path);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_lowercase();
    let title = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("Imported meeting");
    let mut meetings = data::parse(&extension, title, &file.content)?;
    let external = external_ids(&extension, &file.content, meetings.len());
    let mut targets = Vec::new();
    for (index, meeting) in meetings.iter_mut().enumerate() {
        let external = external.get(index).cloned().flatten();
        let identity = external
            .clone()
            .unwrap_or_else(|| format!("{}#{index}", file.path));
        let id = format!(
            "meeting-import:{}",
            sha256(&format!("{provider}:{identity}"))
        );
        rebind(meeting, &id, provider, external.as_deref().unwrap_or(""));
        targets.push(id);
    }
    let existing = existing_ids(runtime, targets.clone()).await?;
    let new = meetings
        .into_iter()
        .zip(&targets)
        .filter(|(_, id)| !existing.contains(*id))
        .map(|(meeting, _)| meeting)
        .collect::<Vec<_>>();
    let imported = new.len() as i64;
    if !new.is_empty() {
        data::import_meetings(runtime, new, CancellationToken::new()).await?;
    }
    let existing_count = targets.len() as i64 - imported;
    let (matched, conflicts) = (0, existing_count);
    let mut statements = vec![data::statement(
        "INSERT INTO migration_import_items (id, run_id, source_path, source_kind, source_sha256, status, discovered_count, imported_count, matched_count, skipped_count, conflict_count, error, completed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, '', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
        vec![
            json!(item),
            json!(run_id),
            json!(file.path),
            json!(source_kind),
            json!(sha),
            json!(if conflicts > 0 {
                "conflict"
            } else {
                "complete"
            }),
            json!(targets.len()),
            json!(imported),
            json!(matched),
            json!(conflicts),
        ],
    )];
    for id in &targets {
        let status = if existing.contains(id) {
            "conflict"
        } else {
            "inserted"
        };
        statements.push(data::statement(
            "INSERT INTO migration_import_targets (id, run_id, item_id, source_path, source_kind, table_name, target_id, status) VALUES (?, ?, ?, ?, ?, 'sessions', ?, ?)",
            vec![json!(format!("{item}:session:{id}")), json!(run_id), json!(item), json!(file.path), json!(source_kind), json!(id), json!(status)],
        ));
    }
    transaction(runtime, statements).await?;
    Ok(ImportResult {
        discovered: targets.len() as i64,
        imported,
        matched,
        conflicts,
        errors: 0,
    })
}

/// Gives a parsed meeting its stable session ID and provider identity.
fn rebind(meeting: &mut data::CanonicalMeeting, id: &str, provider: &str, external: &str) {
    meeting.session["id"] = json!(id);
    meeting.session["external_provider"] = json!(provider);
    meeting.session["external_event_id"] = json!(external);
    for row in meeting
        .documents
        .iter_mut()
        .chain(meeting.transcripts.iter_mut())
        .chain(meeting.participants.iter_mut())
    {
        row["session_id"] = json!(id);
    }
    if let Some(document) = meeting.documents.first_mut() {
        document["id"] = json!(id);
    }
}

/// Each JSON record's own identifier, in the order the generic parser reads records.
fn external_ids(extension: &str, content: &str, count: usize) -> Vec<Option<String>> {
    const KEYS: &[&str] = &[
        "id",
        "meeting_id",
        "meetingId",
        "transcript_id",
        "transcriptId",
        "document_id",
        "documentId",
        "call_id",
        "callId",
        "recording_id",
        "recordingId",
        "conversation_id",
        "conversationId",
        "uuid",
    ];
    let records = (extension == "json")
        .then(|| serde_json::from_str::<Value>(content).ok())
        .flatten()
        .map(|value| match value {
            Value::Array(items) => items,
            value => [
                "meetings",
                "conversations",
                "documents",
                "notes",
                "recordings",
                "results",
                "items",
                "data",
            ]
            .iter()
            .find_map(|key| value[*key].as_array().cloned())
            .unwrap_or_else(|| vec![value]),
        })
        .unwrap_or_default();
    if records.len() != count {
        return vec![None; count];
    }
    records
        .iter()
        .map(|record| {
            KEYS.iter().find_map(|key| match &record[*key] {
                Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
        })
        .collect()
}

async fn prior_import(
    runtime: &RuntimeHandle,
    path: &str,
    kind: &str,
    sha: &str,
) -> Result<Option<i64>> {
    let params = vec![
        json!(path),
        json!(kind),
        json!(sha),
        json!(IMPORTER_VERSION),
    ];
    let rows = runtime
        .read(CancellationToken::new(), move |services| async move {
            services.executor.execute(
                "SELECT item.discovered_count FROM migration_import_items AS item JOIN migration_import_runs AS run ON run.id = item.run_id WHERE item.source_path = ? AND item.source_kind = ? AND item.source_sha256 = ? AND item.status IN ('complete', 'unchanged', 'conflict') AND run.importer_version = ? AND run.dry_run = 0 ORDER BY item.created_at DESC LIMIT 1".into(),
                params,
            ).await.map_err(failure)
        })?
        .receive()
        .await?;
    Ok(rows
        .first()
        .and_then(|row| row["discovered_count"].as_i64()))
}

async fn existing_ids(
    runtime: &RuntimeHandle,
    ids: Vec<String>,
) -> Result<std::collections::HashSet<String>> {
    if ids.is_empty() {
        return Ok(Default::default());
    }
    let sql = format!(
        "SELECT id FROM sessions WHERE id IN ({})",
        vec!["?"; ids.len()].join(",")
    );
    let rows = runtime
        .read(CancellationToken::new(), move |services| async move {
            services
                .executor
                .execute(sql, ids.into_iter().map(Value::String).collect())
                .await
                .map_err(failure)
        })?
        .receive()
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect())
}

async fn transaction(runtime: &RuntimeHandle, statements: Vec<TransactionStatement>) -> Result<()> {
    runtime
        .submit(move |services| async move {
            services
                .executor
                .execute_transaction(statements)
                .await
                .map_err(failure)?;
            Ok(())
        })?
        .receive()
        .await
}

fn sha256(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use desktop_runtime::Profile;

    use super::*;

    #[test]
    fn detection_matches_names_and_bundle_ids_and_always_offers_meet_and_other_apps() {
        let app = |id: &str, name: &str| InstalledApp {
            id: id.into(),
            name: name.into(),
        };
        let found = detect(&[
            app("us.zoom.xos", "zoom.us"),
            app("x", "Slack.app"),
            app("y", "Notes.app"),
        ])
        .iter()
        .map(|provider| provider.id)
        .collect::<Vec<_>>();
        assert_eq!(found, ["google-meet", "slack-huddles", "zoom", "other"]);
    }

    /// External IDs already imported from the provider.
    async fn known_ids(runtime: &RuntimeHandle, provider: &str) -> Result<Vec<String>> {
        let provider = provider.to_owned();
        let rows = runtime
            .read(CancellationToken::new(), move |services| async move {
                services
                    .executor
                    .execute(
                        "SELECT external_event_id FROM sessions WHERE external_provider = ? AND external_event_id <> '' AND deleted_at IS NULL".into(),
                        vec![json!(provider)],
                    )
                    .await
                    .map_err(failure)
            })?
            .receive()
            .await?;
        Ok(rows
            .iter()
            .filter_map(|row| row["external_event_id"].as_str().map(str::to_owned))
            .collect())
    }

    #[test]
    fn repeated_imports_keep_one_session_per_meeting() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(async {
            ready.receive().await.unwrap();
            let file = |content: &str| TextFile {
                path: "export/m1.json".into(),
                content: content.into(),
            };
            let first = run(
                &runtime,
                "other",
                vec![file(r#"{"id":"m1","title":"Sync","notes":"a"}"#)],
            )
            .await
            .unwrap();
            assert_eq!((first.imported, first.conflicts), (1, 0));
            // The same file is recognized by its content; an edited one by its meeting ID.
            let same = run(
                &runtime,
                "other",
                vec![file(r#"{"id":"m1","title":"Sync","notes":"a"}"#)],
            )
            .await
            .unwrap();
            let edited = run(
                &runtime,
                "other",
                vec![file(r#"{"id":"m1","title":"Sync","notes":"b"}"#)],
            )
            .await
            .unwrap();
            assert_eq!(same.imported, 0);
            assert_eq!((edited.imported, edited.conflicts), (0, 1));
            assert_eq!(known_ids(&runtime, "other").await.unwrap(), ["m1"]);
            assert_eq!(history(&runtime).await.unwrap().len(), 3);
            runtime.shutdown().await.unwrap();
        });
    }
}
