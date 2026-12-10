//! `settings/stats/{badges,badge-queries,badge-collection}`: "Your badges", their progress and
//! the collected state kept per owner in `app_settings`.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use desktop_runtime::{Result, RuntimeHandle, ServiceError};
use gpui::{SharedString, div, prelude::*, px};
use serde_json::{Value, json};
use takeaway_db_execute::TransactionStatement;

use super::Record;
use crate::ui::theme::{Theme, radius};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Signup,
    Onboarding,
    Conversations,
    Weeks,
}

pub struct Badge {
    /// Persisted; keep stable when names or artwork change.
    pub id: &'static str,
    pub metric: Metric,
    pub target: u32,
    pub name: &'static str,
    pub description: &'static str,
}

pub const BADGES: [Badge; 9] = [
    Badge {
        id: "hello",
        metric: Metric::Signup,
        target: 1,
        name: "Hello, Takeaway",
        description: "Create your Takeaway account. A place for your conversations to call home.",
    },
    Badge {
        id: "all-set",
        metric: Metric::Onboarding,
        target: 1,
        name: "All set",
        description: "Complete onboarding. You're ready for your next conversation.",
    },
    Badge {
        id: "first-words",
        metric: Metric::Conversations,
        target: 1,
        name: "First words",
        description: "Capture your first conversation. Every collection starts somewhere.",
    },
    Badge {
        id: "good-listener",
        metric: Metric::Conversations,
        target: 10,
        name: "Good listener",
        description: "Capture 10 conversations. More moments you can return to.",
    },
    Badge {
        id: "memory-keeper",
        metric: Metric::Conversations,
        target: 50,
        name: "Memory keeper",
        description: "Capture 50 conversations. A growing collection of ideas and decisions.",
    },
    Badge {
        id: "story-collector",
        metric: Metric::Conversations,
        target: 100,
        name: "Story collector",
        description: "Capture 100 conversations. A hundred stories, saved in your own words.",
    },
    Badge {
        id: "living-library",
        metric: Metric::Conversations,
        target: 250,
        name: "Living library",
        description: "Capture 250 conversations. Your own library of shared knowledge.",
    },
    Badge {
        id: "finding-rhythm",
        metric: Metric::Weeks,
        target: 4,
        name: "Finding your rhythm",
        description: "Capture conversations in 4 different weeks. They don't need to be consecutive.",
    },
    Badge {
        id: "familiar-face",
        metric: Metric::Weeks,
        target: 12,
        name: "Familiar face",
        description: "Capture conversations in 12 different weeks. A little at a time, at your own pace.",
    },
];

/// Each badge's value, capped at its target.
pub fn progress(
    records: &[Record],
    signed_up: bool,
    onboarding_complete: bool,
    now: DateTime<Utc>,
    zone: Tz,
    monday: bool,
) -> Vec<u32> {
    let now_ms = now.timestamp_millis();
    let mut sessions = BTreeSet::new();
    let mut weeks = BTreeSet::new();
    for record in records {
        if record.is_demo || record.started_at > now_ms {
            continue;
        }
        let Some(date) = zone.timestamp_millis_opt(record.started_at).single() else {
            continue;
        };
        sessions.insert(record.session_id.as_str());
        let day = date.date_naive();
        let offset = if monday {
            day.weekday().num_days_from_monday()
        } else {
            day.weekday().num_days_from_sunday()
        };
        weeks.insert(day - Duration::days(offset.into()));
    }
    BADGES
        .iter()
        .map(|badge| {
            let value = match badge.metric {
                Metric::Signup => u32::from(signed_up),
                Metric::Onboarding => u32::from(onboarding_complete),
                Metric::Conversations => sessions.len() as u32,
                Metric::Weeks => weeks.len() as u32,
            };
            value.min(badge.target)
        })
        .collect()
}

fn prefix(owner: &str) -> String {
    format!("personal-badges.v1:{owner}:")
}

/// Collected time by badge id; malformed rows are skipped.
pub fn parse_collected(rows: &[Value]) -> HashMap<&'static str, DateTime<Utc>> {
    let mut collected = HashMap::new();
    for row in rows {
        let Some(badge) = row["value_json"]
            .as_str()
            .and_then(|json| serde_json::from_str::<Value>(json).ok())
        else {
            continue;
        };
        let Some(definition) = BADGES.iter().find(|entry| badge["id"] == entry.id) else {
            continue;
        };
        if let Some(at) = badge["collectedAt"]
            .as_str()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        {
            collected.insert(definition.id, at.with_timezone(&Utc));
        }
    }
    collected
}

pub struct Collection {
    pub collected: HashMap<&'static str, DateTime<Utc>>,
    pub onboarding_complete: bool,
}

pub async fn load(runtime: &RuntimeHandle, owner: String) -> Result<Collection> {
    runtime
        .submit(move |services| async move {
            let prefix = prefix(&owner);
            let rows = services
                .executor
                .execute(
                    "SELECT value_json FROM app_settings WHERE substr(id, 1, length(?)) = ?".into(),
                    vec![json!(prefix), json!(prefix)],
                )
                .await
                .map_err(failure)?;
            let onboarding = services
                .executor
                .execute(
                    "SELECT value_json FROM app_settings WHERE id = ?".into(),
                    vec![json!(crate::product::onboarding::NEEDED_KEY)],
                )
                .await
                .map_err(failure)?;
            let stored = onboarding
                .first()
                .and_then(|row| row["value_json"].as_str())
                .and_then(|json| serde_json::from_str::<Value>(json).ok());
            Ok(Collection {
                collected: parse_collected(&rows),
                onboarding_complete: !crate::product::onboarding::needed(stored.as_ref()),
            })
        })?
        .receive()
        .await
}

/// A badge is collected once; later collections keep the first time.
pub async fn collect(runtime: &RuntimeHandle, owner: String, ids: Vec<&'static str>) -> Result<()> {
    let at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    runtime
        .submit(move |services| async move {
            let statements = ids
                .into_iter()
                .map(|id| TransactionStatement {
                    sql: "INSERT INTO app_settings (id, value_json, updated_at) VALUES (?, ?, ?) ON CONFLICT(id) DO NOTHING".into(),
                    params: vec![
                        json!(format!("{}{id}", prefix(&owner))),
                        json!(json!({"id": id, "collectedAt": at}).to_string()),
                        json!(at),
                    ],
                    expected_rows_affected: None,
                })
                .collect();
            services
                .executor
                .execute_transaction(statements)
                .await
                .map(|_| ())
                .map_err(failure)
        })?
        .receive()
        .await
}

fn failure(error: impl std::fmt::Display) -> ServiceError {
    ServiceError::Failed(error.to_string().into())
}

/// A badge's emblem: the ring-and-dot mark as a medallion, one more dot the further along
/// the badge is. Collected ones are filled with the accent; the rest wait as an outline.
pub fn emblem(id: &'static str, collected: bool, large: bool, colors: &Theme) -> gpui::Div {
    let size = if large { 144. } else { 96. };
    let dots = BADGES
        .iter()
        .position(|badge| badge.id == id)
        .map_or(1, |index| index + 1);
    let (fill, ring, ink) = if collected {
        (
            colors.primary,
            colors.primary_foreground.opacity(0.9),
            colors.primary_foreground,
        )
    } else {
        (
            colors.muted.opacity(0.4),
            colors.muted_foreground.opacity(0.35),
            colors.muted_foreground.opacity(0.45),
        )
    };
    let inner = size * 0.6;
    let dot = size * 0.075;
    let orbit = inner * 0.27;
    let marks = (0..dots).map(move |index| {
        let (x, y) = if dots == 1 {
            (0., 0.)
        } else {
            let angle =
                std::f32::consts::TAU * index as f32 / dots as f32 - std::f32::consts::FRAC_PI_2;
            (orbit * angle.cos(), orbit * angle.sin())
        };
        div()
            .absolute()
            .left(px(size / 2. + x - dot / 2.))
            .top(px(size / 2. + y - dot / 2.))
            .size(px(dot))
            .rounded(radius::ROUND)
            .bg(ink)
    });
    div()
        .relative()
        .flex_shrink_0()
        .size(px(size))
        .rounded(radius::ROUND)
        .bg(fill)
        .border_1()
        .border_color(if collected { fill } else { ring })
        .when(collected, |view| view.shadow_md())
        .child(
            div()
                .absolute()
                .left(px((size - inner) / 2.))
                .top(px((size - inner) / 2.))
                .size(px(inner))
                .rounded(radius::ROUND)
                .border_2()
                .border_color(ring),
        )
        .children(marks)
}

/// What a badge still needs. Before the first step it names the goal, never "0 / 10".
pub fn progress_label(badge: &Badge, value: u32, cx: &gpui::App) -> SharedString {
    let (started, goal) = match badge.metric {
        Metric::Conversations if badge.target == 1 => {
            return crate::i18n::t_shared("Your first conversation", cx);
        }
        Metric::Conversations => ("{value} / {target} conversations", "{target} conversations"),
        Metric::Weeks => ("{value} / {target} active weeks", "{target} active weeks"),
        Metric::Signup => return crate::i18n::t_shared("Create your account", cx),
        Metric::Onboarding => return crate::i18n::t_shared("Complete onboarding", cx),
    };
    crate::i18n::tf(
        if value == 0 { goal } else { started },
        &[
            ("value", &value.to_string()),
            ("target", &badge.target.to_string()),
        ],
        cx,
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn record(id: &str, day: &str, demo: bool) -> Record {
        let date: NaiveDate = day.parse().unwrap();
        Record {
            session_id: id.into(),
            started_at: Utc
                .from_utc_datetime(&date.and_hms_opt(9, 0, 0).unwrap())
                .timestamp_millis(),
            duration_ms: 0,
            is_demo: demo,
        }
    }

    #[test]
    fn badge_progress_skips_the_demo_and_counts_distinct_weeks() {
        let now = Utc.with_ymd_and_hms(2026, 11, 17, 12, 0, 0).unwrap();
        let records = [
            record("a", "2026-11-16", false),
            record("a", "2026-11-16", false),
            record("b", "2026-11-02", false),
            record("demo", "2026-11-10", true),
            record("future", "2026-12-01", false),
        ];
        let values = progress(&records, false, true, now, Tz::UTC, true);
        let value = |id: &str| values[BADGES.iter().position(|badge| badge.id == id).unwrap()];
        assert_eq!(value("hello"), 0);
        assert_eq!(value("all-set"), 1);
        assert_eq!(value("first-words"), 1);
        assert_eq!(value("good-listener"), 2);
        assert_eq!(value("finding-rhythm"), 2);
    }

    #[test]
    fn collected_badges_keep_their_first_time_and_ignore_malformed_rows() {
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("library.sqlite"),
        })
        .unwrap();
        futures::executor::block_on(async {
            ready.receive().await.unwrap();
            collect(&runtime, "owner".into(), vec!["hello"])
                .await
                .unwrap();
            let first = load(&runtime, "owner".into()).await.unwrap().collected["hello"];
            collect(&runtime, "owner".into(), vec!["hello", "all-set"])
                .await
                .unwrap();
            runtime
                .submit(|services| async move {
                    services
                        .executor
                        .execute(
                            "INSERT INTO app_settings (id, value_json) VALUES ('personal-badges.v1:owner:bad', 'nope')".into(),
                            vec![],
                        )
                        .await
                        .map(|_| ())
                        .map_err(failure)
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
            let collection = load(&runtime, "owner".into()).await.unwrap();
            assert_eq!(collection.collected["hello"], first);
            assert_eq!(collection.collected.len(), 2);
            assert!(
                load(&runtime, "other".into())
                    .await
                    .unwrap()
                    .collected
                    .is_empty()
            );
            runtime.shutdown().await.unwrap();
        });
    }
}
