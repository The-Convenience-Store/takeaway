use sqlx::{QueryBuilder, Sqlite, SqliteConnection};

pub const DEFAULT_USER_ID: &str = "00000000-0000-0000-0000-000000000000";

pub const ORGANIZATION_ID_BY_NAME_SQL: &str = "IFNULL((
  SELECT id
  FROM organizations
  WHERE deleted_at IS NULL AND ? <> '' AND lower(name) = lower(?)
  ORDER BY created_at, id
  LIMIT 1
), '')";

pub const OWNER_USER_ID_SQL: &str =
    "COALESCE(NULLIF(?, ''), '00000000-0000-0000-0000-000000000000')";

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct CalendarSyncRow {
    pub id: String,
    pub tracking_id_calendar: String,
    pub name: String,
    pub enabled: bool,
    pub provider: String,
    pub source: String,
    pub color: String,
    pub connection_id: String,
    pub created_at: String,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct EventSyncRow {
    pub id: String,
    pub tracking_id_event: String,
    pub calendar_id: String,
    pub title: String,
    pub started_at: String,
    pub ended_at: String,
    pub location: String,
    pub meeting_link: String,
    pub description: String,
    pub note: String,
    pub recurrence_series_id: String,
    pub has_recurrence_rules: bool,
    pub is_all_day: bool,
    pub provider: String,
    pub created_at: String,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionSyncRow {
    pub id: String,
    pub owner_user_id: String,
    pub event_json: String,
    pub tracking_id: String,
    pub calendar_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ParticipantHumanRow {
    pub id: String,
    pub email: String,
    pub name: String,
    pub organization_id: String,
    /// Lowercased email (primary or additional) that matched the lookup list.
    pub match_email: String,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ParticipantMappingRow {
    pub id: String,
    pub session_id: String,
    pub human_id: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AppSettingRow {
    pub id: String,
    pub value_json: String,
}

pub async fn list_humans_by_emails(
    conn: &mut SqliteConnection,
    emails: &[String],
) -> Result<Vec<ParticipantHumanRow>, sqlx::Error> {
    if emails.is_empty() {
        return Ok(Vec::new());
    }
    let emails: Vec<String> = emails.iter().map(|email| email.to_lowercase()).collect();
    let mut builder: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT id, email, name, organization_id, match_email
            FROM (
              SELECT humans.id, humans.email, humans.name, humans.organization_id,
                lower(humans.email) AS match_email, 0 AS match_rank,
                humans.created_at AS created_at
              FROM humans
              WHERE humans.deleted_at IS NULL
                AND lower(humans.email) IN (",
    );
    {
        let mut separated = builder.separated(", ");
        for email in &emails {
            separated.push_bind(email);
        }
    }
    builder.push(format!(
        ")
              UNION ALL
              SELECT humans.id, humans.email, humans.name, humans.organization_id,
                lower(additional_email.value), 1, humans.created_at
              FROM humans,
                {} AS additional_email
              WHERE humans.deleted_at IS NULL
                AND lower(additional_email.value) IN (",
        crate::human_additional_emails_json_each_sql("humans")
    ));
    {
        let mut separated = builder.separated(", ");
        for email in &emails {
            separated.push_bind(email);
        }
    }
    builder.push(")\n            )\n            ORDER BY match_rank, created_at, id");
    builder
        .build_query_as::<ParticipantHumanRow>()
        .fetch_all(&mut *conn)
        .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_human_if_missing(
    conn: &mut SqliteConnection,
    id: &str,
    owner_user_id: &str,
    name: &str,
    email: &str,
    company_name: &str,
    now: &str,
) -> Result<u64, sqlx::Error> {
    let sql = format!(
        "INSERT INTO humans (
          id,
          owner_user_id,
          name,
          email,
          organization_id,
          created_at,
          updated_at,
          deleted_at
        )
        SELECT
          ?,
          {OWNER_USER_ID_SQL},
          ?,
          ?,
          {ORGANIZATION_ID_BY_NAME_SQL},
          ?,
          ?,
          NULL
        WHERE NOT EXISTS (
          SELECT 1
          FROM humans
          WHERE deleted_at IS NULL AND {}
        )",
        crate::human_has_email_sql("humans", "?")
    );
    let result = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(owner_user_id)
        .bind(name)
        .bind(email)
        .bind(company_name)
        .bind(company_name)
        .bind(now)
        .bind(now)
        .bind(email)
        .bind(email)
        .execute(&mut *conn)
        .await?;
    Ok(result.rows_affected())
}

pub async fn list_app_setting_rows(
    conn: &mut SqliteConnection,
    ids: &[&str],
) -> Result<Vec<AppSettingRow>, sqlx::Error> {
    let mut builder: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT id, value_json
          FROM app_settings
          WHERE id IN (",
    );
    {
        let mut separated = builder.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
    }
    builder.push(")");
    builder
        .build_query_as::<AppSettingRow>()
        .fetch_all(&mut *conn)
        .await
}

pub async fn update_app_setting_value(
    conn: &mut SqliteConnection,
    id: &str,
    next_json: &str,
    now: &str,
    expected_json: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE app_settings
                SET value_json = ?, updated_at = ?
                WHERE id = ? AND value_json = ?",
    )
    .bind(next_json)
    .bind(now)
    .bind(id)
    .bind(expected_json)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

pub async fn insert_app_setting(
    conn: &mut SqliteConnection,
    id: &str,
    next_json: &str,
    now: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO app_settings (id, value_json, updated_at)
                VALUES (?, ?, ?)
                ON CONFLICT(id) DO NOTHING",
    )
    .bind(id)
    .bind(next_json)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use takeaway_db_core::Db;

    use super::*;
    use crate::prepare_schema;

    async fn test_db() -> Db {
        let db = Db::connect_memory_plain().await.unwrap();
        prepare_schema(&db).await.unwrap();
        db
    }

    #[tokio::test]
    async fn list_humans_by_emails_matches_additional_email_case_insensitively() {
        let db = test_db().await;
        sqlx::query(
            "INSERT INTO humans (id, owner_user_id, name, email, metadata_json)
             VALUES ('human-1', 'user-1', 'Ada', 'ada@example.com',
               json_object('additionalEmails', json_array('alias@x.example.com')))",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let mut conn = db.pool().acquire().await.unwrap();

        let rows = list_humans_by_emails(&mut conn, &["ALIAS@x.example.com".to_string()])
            .await
            .unwrap();

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "human-1");
        assert_eq!(rows[0].email, "ada@example.com");
        assert_eq!(rows[0].match_email, "alias@x.example.com");
    }

    #[tokio::test]
    async fn insert_human_if_missing_skips_when_additional_email_matches() {
        let db = test_db().await;
        sqlx::query(
            "INSERT INTO humans (id, owner_user_id, name, email, metadata_json)
             VALUES ('human-1', 'user-1', 'Ada', 'ada@example.com',
               json_object('additionalEmails', json_array('alias@x.example.com')))",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let mut conn = db.pool().acquire().await.unwrap();

        let inserted = insert_human_if_missing(
            &mut conn,
            "human-new",
            "user-1",
            "Alias",
            "ALIAS@x.example.com",
            "",
            "2026-01-01T00:00:00.000Z",
        )
        .await
        .unwrap();

        assert_eq!(inserted, 0);
    }
}
